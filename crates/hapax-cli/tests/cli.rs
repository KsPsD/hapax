//! `hapax` 바이너리를 합성 말뭉치로 돌린다. 설정·캐시는 임시 폴더로 돌린다(`HAPAX_CONFIG_DIR`·`XDG_CACHE_HOME`).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::corpus::{CorpusConfig, read};
use hapax_core::index::{self, Index};
use hapax_core::oracle::Oracle;
use hapax_core::search::Bm25;
use serde_json::Value;

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// CLI 가 내놓는 arm 셋(`--arm` 값).
const ARMS: [&str; 3] = ["ws", "m", "m-mixed"];

struct Fixture {
    dir: PathBuf,
    root: PathBuf,
    name: String,
    /// `search`·`index`·`mcp` 에 `--arm` 이 없으면 붙이는 arm. 신선도·병합·manifest 같은 기계 시험은 사전 적재 없이
    /// 빠른 ws 로 돈다(기본값이 ws 이던 때와 같은 시험이다). arm 마다 같은 길인지는 [`ARMS`] 루프가, 기본값
    /// 자체는 [`Fixture::with_cli_default`] 로 만든 시험이 본다.
    arm: Option<&'static str>,
}

impl Fixture {
    fn new() -> Self {
        let mut fixture = Self::with_cli_default();
        fixture.arm = Some("ws");
        fixture
    }

    /// `--arm` 을 붙이지 않는다(CLI 기본값을 쓴다).
    fn with_cli_default() -> Self {
        let n = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("hapax-cli-test-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("notes");
        fs::create_dir_all(&root).unwrap();
        let fixture = Self {
            dir,
            root,
            name: "t".to_owned(),
            arm: None,
        };
        fixture.config(&[], &[]);
        fixture
    }

    fn config(&self, exclude_dirs: &[&str], exclude_if_contains: &[&str]) {
        let path = self.config_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let json = serde_json::json!({
            "name": self.name,
            "root": self.root,
            "exclude_dirs": exclude_dirs,
            "exclude_if_contains": exclude_if_contains,
        });
        fs::write(path, serde_json::to_string_pretty(&json).unwrap()).unwrap();
    }

    fn config_path(&self) -> PathBuf {
        self.dir
            .join("config/corpora")
            .join(format!("{}.json", self.name))
    }

    fn corpus_config(&self) -> CorpusConfig {
        CorpusConfig::from_path(&self.config_path()).unwrap()
    }

    fn cache(&self) -> PathBuf {
        self.dir.join("cache/hapax/corpora").join(&self.name)
    }

    fn write(&self, relative: &str, bytes: impl AsRef<[u8]>) {
        let path = self.root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut args = args.to_vec();
        if let Some(arm) = self.arm
            && matches!(args.first(), Some(&("search" | "index" | "mcp")))
            && !args.contains(&"--arm")
        {
            args.extend(["--arm", arm]);
        }
        Command::new(env!("CARGO_BIN_EXE_hapax"))
            .args(&args)
            .env("HAPAX_CONFIG_DIR", self.dir.join("config"))
            .env("XDG_CACHE_HOME", self.dir.join("cache"))
            .env_remove("HAPAX_CACHE")
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    /// `search <query> --corpus t --json` + 덧붙인 인자.
    fn search(&self, query: &str, extra: &[&str]) -> Value {
        let mut args = vec!["search", query, "--corpus", &self.name, "--json"];
        args.extend_from_slice(extra);
        let out = self.ok(&args);
        assert!(out.stdout.len() <= 64 * 1024);
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn index(&self, arm: &str) {
        self.ok(&["index", "--corpus", &self.name, "--arm", arm]);
    }

    fn manifest(&self, arm: &str) -> Value {
        serde_json::from_slice(
            &fs::read(self.cache().join(format!("manifest-{arm}.json"))).unwrap(),
        )
        .unwrap()
    }

    fn index_bytes(&self, arm: &str) -> Vec<u8> {
        fs::read(self.cache().join(format!("index-{arm}.idx"))).unwrap()
    }

    /// manifest 의 `index_checksum` 이 색인 헤더와 같은가.
    fn pair_matches(&self, arm: &str) -> bool {
        let header = index::read_header(&self.cache().join(format!("index-{arm}.idx"))).unwrap();
        self.manifest(arm)["index_checksum"] == hex(&header.checksum)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn paths(response: &Value) -> Vec<String> {
    response["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["path"].as_str().unwrap().to_owned())
        .collect()
}

fn basic(f: &Fixture) {
    f.write(
        "rust.md",
        "# Rust\n\nRust 로 만든 검색 엔진이다.\nBM25 를 쓴다.\n",
    );
    f.write("a/korean.md", "형태소 분석기는 검색을 돕는다\n");
    f.write(
        "a/b/deep.md",
        "## 깊은 곳\n여기는 tantivy 와 hapax 를 견준다\n",
    );
    f.write("empty.md", "");
}

fn set_mtime(path: &Path, time: SystemTime) {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

#[test]
fn index_then_search_finds_the_expected_hit() {
    let f = Fixture::new();
    basic(&f);
    let first = f.search("tantivy", &[]);
    // 색인이 없었으므로 만들고 검색했다.
    assert_eq!(first["refreshed"], true);
    assert_eq!(first["index_stale"], Value::Null);
    assert_eq!(first["explain_dropped"], false);
    assert_eq!(first["filtered"], 0);
    assert_eq!(first["corpus"], "t");
    assert_eq!(first["arm"], "ws");
    assert_eq!(
        (first["k1"].as_f64(), first["b"].as_f64()),
        (Some(0.9), Some(0.4))
    );
    assert_eq!(first["snapshot"].as_str().unwrap().len(), 16);
    let hits = first["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    let path = hit["path"].as_str().unwrap();
    assert!(Path::new(path).is_absolute());
    assert_eq!(path, f.root.join("a/b/deep.md").to_str().unwrap());
    assert_eq!(hit["heading_path"], serde_json::json!(["깊은 곳"]));
    assert_eq!(hit["line_range"], serde_json::json!([2, 2]));
    assert_eq!(hit["snippet"], "여기는 tantivy 와 hapax 를 견준다");
    assert_eq!(hit["stale"], false);
    assert_eq!(hit["explain"], Value::Null);
    // 두 번째는 다시 만들지 않는다.
    let second = f.search("tantivy", &[]);
    assert_eq!(second["refreshed"], false);
    assert_eq!(second["snapshot"], first["snapshot"]);
    // 사람용 출력.
    let out = f.ok(&["search", "tantivy", "--corpus", "t"]);
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines = text.lines();
    let head = lines.next().unwrap();
    assert!(head.ends_with(&format!("{path}:2-2  [깊은 곳]")), "{head}");
    assert_eq!(lines.next(), Some("    여기는 tantivy 와 hapax 를 견준다"));
}

#[test]
fn same_input_gives_the_same_index_bytes() {
    let f = Fixture::new();
    basic(&f);
    for arm in ARMS {
        f.index(arm);
        let first = f.index_bytes(arm);
        f.index(arm);
        assert_eq!(first, f.index_bytes(arm), "{arm}");
        assert!(f.pair_matches(arm));
    }
}

/// CLI 의 top-k 가 같은 글을 oracle 로 채점한 top-k 와 (id, 점수 비트)까지 같다.
#[test]
fn results_match_the_oracle() {
    let f = Fixture::new();
    for i in 0..40 {
        let words: Vec<String> = (0..(i % 7 + 3))
            .map(|j| {
                ["검색", "엔진", "rust", "색인", "노트", "bm25", "질의"][(i * 3 + j) % 7].to_owned()
            })
            .collect();
        f.write(
            &format!("d{i:02}.md"),
            format!("{}\n둘째 줄 {}\n", words.join(" "), i),
        );
    }
    let notes = read(&f.corpus_config()).unwrap();
    for (arm_name, arm) in [("ws", Arm::Ws), ("m", Arm::M), ("m-mixed", Arm::MMixed)] {
        let analyzer = Analyzer::new(arm).unwrap();
        let tokens: Vec<_> = notes
            .passages
            .iter()
            .map(|p| analyzer.tokens(&p.text).unwrap())
            .collect();
        let oracle = Oracle::from_docs(tokens.iter().map(Vec::as_slice));
        for (query, k1, b) in [
            ("검색 엔진", "0.9", "0.4"),
            ("rust 색인 질의 rust", "1.2", "0.75"),
        ] {
            let params = Bm25::new(k1.parse().unwrap(), b.parse().unwrap()).unwrap();
            let expected = oracle
                .search(&analyzer.terms(query).unwrap(), params, 10)
                .unwrap();
            let got = f.search(
                query,
                &["--arm", arm_name, "-k", "10", "--k1", k1, "--b", b],
            );
            let hits = got["hits"].as_array().unwrap();
            assert_eq!(hits.len(), expected.len(), "{arm_name} {query}");
            for (hit, want) in hits.iter().zip(&expected) {
                assert_eq!(hit["id"], notes.passages[want.doc as usize].docid);
                assert_eq!(
                    hit["score"].as_f64().unwrap().to_bits(),
                    want.score.to_bits(),
                    "{arm_name} {query}"
                );
            }
        }
    }
}

/// `--arm m-mixed` 는 core 의 M-mixed 분석기(벤치 `notes-core-index --arm m-mixed` 와 같은 분석 fingerprint)로 색인하고
/// 질의를 나눈다. 복합어의 원형이 질의 단어가 되고(M 에는 없다), 긴 줄의 snippet 창도 그 분석기로 첫 일치를 찾는다.
#[test]
fn m_mixed_indexes_and_queries_with_the_core_analyzer() {
    let f = Fixture::new();
    f.write("flower.md", "# 꽃\n\n무궁화 꽃이 피었습니다\n");
    f.write("pool.md", "수영장에선 갔다\n");
    let filler = "가나다 ".repeat(120);
    f.write("long.md", format!("{filler}무궁화 끝 {filler}\n"));
    f.index("m-mixed");
    let fingerprint = hex(&Analyzer::new(Arm::MMixed).unwrap().fingerprint().unwrap());
    assert_eq!(f.manifest("m-mixed")["arm"], "m-mixed");
    assert_eq!(f.manifest("m-mixed")["analysis_fingerprint"], fingerprint);
    let header = index::read_header(&f.cache().join("index-m-mixed.idx")).unwrap();
    assert_eq!(header.arm, Arm::MMixed);
    assert_eq!(hex(&header.analysis), fingerprint);

    let terms = |r: &Value| -> Vec<String> {
        r["hits"][0]["explain"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["term"].as_str().unwrap().to_owned())
            .collect()
    };
    let mixed = f.search("무궁화", &["--arm", "m-mixed", "--explain"]);
    assert_eq!(mixed["arm"], "m-mixed");
    assert_eq!(terms(&mixed), ["무궁화", "무궁", "화"]);
    let m = f.search("무궁화", &["--arm", "m", "--explain"]);
    assert_eq!(terms(&m), ["무궁", "화"]);
    // 활용형 원형(`갔`)도 질의 단어다. M 은 `가` 만 남긴다.
    let r = f.search("갔다", &["--arm", "m-mixed", "--explain"]);
    assert_eq!(terms(&r), ["갔", "가"]);
    assert!(paths(&r)[0].ends_with("/pool.md"), "{r}");

    let hit = mixed["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["path"].as_str().unwrap().ends_with("/long.md"))
        .unwrap();
    let snippet = hit["snippet"].as_str().unwrap();
    assert!(snippet.contains("무궁화"), "{snippet}");
    assert!(
        snippet.starts_with('…') && snippet.ends_with('…'),
        "{snippet}"
    );
    assert!(snippet.chars().count() <= 320);
    check_hit_ranges(hit);
}

#[test]
fn explain_contributions_sum_to_the_score() {
    let f = Fixture::new();
    basic(&f);
    f.write("more.md", "Rust rust 검색 검색 검색 엔진 BM25\n");
    for arm in ARMS {
        let r = f.search("rust 검색 엔진 bm25 없는낱말", &["--arm", arm, "--explain"]);
        let hits = r["hits"].as_array().unwrap();
        assert!(!hits.is_empty());
        for hit in hits {
            let terms = hit["explain"].as_array().unwrap();
            let mut sum = 0.0;
            for t in terms {
                sum += t["contribution"].as_f64().unwrap();
                assert!(t["df"].as_u64().is_some() && t["idf"].as_f64().unwrap() > 0.0);
                if t["tf"] == 0 {
                    assert_eq!(t["contribution"], 0.0);
                }
            }
            let score = hit["score"].as_f64().unwrap();
            // 비트 일치는 프로세스 안 테스트(query::tests)가 본다. JSON 을 serde_json 기본 파서로 다시 읽으면
            // 마지막 비트가 흔들릴 수 있다.
            assert!((score - sum).abs() <= 1e-9, "{arm}: {score} vs {sum}");
        }
    }
}

#[test]
fn stale_files_and_config_under_never_and_auto() {
    let f = Fixture::new();
    basic(&f);
    f.index("ws");
    let stale = |r: &Value| r["index_stale"].clone();
    let fresh = f.search("rust", &["--refresh", "never"]);
    assert_eq!(stale(&fresh), Value::Null);
    assert_eq!(fresh["refreshed"], false);

    // 수정(크기가 바뀐다).
    f.write(
        "rust.md",
        "# Rust\n\nRust 로 만든 검색 엔진이다. 더 길다.\nBM25 를 쓴다.\n",
    );
    let r = f.search("rust", &["--refresh", "never"]);
    assert_eq!(
        stale(&r),
        serde_json::json!({"added": 0, "changed": 1, "removed": 0, "skipped": false})
    );
    assert_eq!(r["refreshed"], false);
    // 사람용 출력의 맨 위는 경고 줄이다.
    let text = String::from_utf8(
        f.ok(&["search", "rust", "--corpus", "t", "--refresh", "never"])
            .stdout,
    )
    .unwrap();
    assert!(
        text.starts_with("⚠ 색인이 낡았다(추가 0 · 변경 1 · 삭제 0)"),
        "{text}"
    );
    let out = f.ok(&["search", "rust", "--corpus", "t", "--json"]);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (r["refreshed"].clone(), stale(&r)),
        (Value::Bool(true), Value::Null)
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("다시 만들었다"));

    // 추가.
    f.write("new.md", "새 노트 rust\n");
    let r = f.search("rust", &["--refresh", "never"]);
    assert_eq!(stale(&r)["added"], 1);
    assert!(
        !paths(&r).iter().any(|p| p.ends_with("new.md")),
        "옛 색인에는 없다"
    );
    let r = f.search("rust", &[]);
    assert_eq!(r["refreshed"], true);
    assert!(paths(&r).iter().any(|p| p.ends_with("new.md")));

    // 삭제.
    fs::remove_file(f.root.join("new.md")).unwrap();
    let r = f.search("rust", &["--refresh", "never"]);
    assert_eq!(stale(&r)["removed"], 1);
    // 지워진 파일의 hit 는 stale 이고 snippet 이 비어 있다.
    let gone = r["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["path"].as_str().unwrap().ends_with("new.md"))
        .unwrap();
    assert_eq!(gone["stale"], true);
    assert_eq!(gone["snippet"], "");
    assert_eq!(gone["line_range"], Value::Null);
    assert_eq!(f.search("rust", &[])["refreshed"], true);

    // 설정 변경(제외 폴더를 더한다): never 는 옛 색인을 쓰지 않는다(지금 제외 규칙이 효력이 없으므로).
    f.config(&["a/"], &[]);
    let out = f.run(&[
        "search",
        "형태소",
        "--corpus",
        "t",
        "--json",
        "--refresh",
        "never",
    ]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("설정이 바뀌었다"));
    let r = f.search("형태소", &[]);
    assert_eq!(r["refreshed"], true);
    assert!(
        r["hits"].as_array().unwrap().is_empty(),
        "새 설정으로 빠졌다"
    );
}

/// 리뷰 반례 1: 색인 뒤 설정에 제외 폴더를 더하고 never 로 검색하면, 그 폴더의 본문이 나오지 않는다.
#[test]
fn never_does_not_serve_a_folder_excluded_after_indexing() {
    let f = Fixture::new();
    f.write("private/two.md", "zebraword 비공개 본문\n");
    f.write("open.md", "zebraword 공개 본문\n");
    f.index("ws");
    f.config(&["private/"], &[]);
    let out = f.run(&[
        "search",
        "zebraword",
        "--corpus",
        "t",
        "--json",
        "--refresh",
        "never",
    ]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("비공개 본문"));
    let r = f.search("zebraword", &[]);
    assert_eq!(paths(&r).len(), 1);
    assert!(paths(&r)[0].ends_with("/open.md"));
}

/// 리뷰 반례 2: 색인 뒤 파일에 제외 문자열을 넣으면, never 에서도(크기가 바뀐 수정) auto 에서도(크기·mtime 을
/// 되돌린 수정) 그 hit 는 나오지 않는다. 지금 바이트로 제외 규칙을 다시 걸기 때문이다.
#[test]
fn hits_are_refiltered_with_the_current_content() {
    let f = Fixture::new();
    f.config(&[], &["acmecorp"]);
    f.write("a/three.md", "zebraword 셋째 노트\n");
    f.write("a/four.md", "zebraword 넷째 노트 abcdefgh\n");
    f.index("ws");
    f.write("a/three.md", "zebraword 셋째 노트\nAcmeCorp 와의 일\n");
    let r = f.search("zebraword", &["--refresh", "never"]);
    assert_eq!(r["index_stale"]["changed"], 1);
    assert_eq!(paths(&r).len(), 1, "{r}");
    // 걸러진 hit 는 수로 알린다("맞는 문서가 적다"와 "걸러졌다"를 가르게).
    assert_eq!(r["filtered"], 1, "{r}");
    assert!(paths(&r)[0].ends_with("/four.md"));
    assert!(!r.to_string().to_lowercase().contains("acmecorp"));

    // 크기·mtime 이 그대로인 수정: 말뭉치는 최신으로 보이지만(재색인 없음) hit 는 걸러진다.
    f.index("ws");
    let four = f.root.join("a/four.md");
    let mtime = fs::metadata(&four).unwrap().modified().unwrap();
    f.write("a/four.md", "zebraword 넷째 노트 acmecorp\n");
    set_mtime(&four, mtime);
    for refresh in ["auto", "never"] {
        let r = f.search("zebraword", &["--refresh", refresh]);
        assert_eq!(r["refreshed"], false, "{refresh}");
        assert_eq!(r["index_stale"], Value::Null, "{refresh}");
        assert!(r["hits"].as_array().unwrap().is_empty(), "{refresh}: {r}");
        assert_eq!(r["filtered"], 1, "{refresh}: {r}");
    }
}

/// 내용이 그대로인 stat 변경(touch)은 재색인하지 않는다. auto 는 manifest 의 (크기, mtime)만 고치고, 색인과
/// `index_checksum` 은 그대로다. never 는 고치지 않고 최신으로 본다.
#[test]
fn touch_without_content_change_does_not_reindex() {
    let f = Fixture::new();
    basic(&f);
    f.config(&["a/b/"], &["acmecorp"]);
    f.write("excluded.md", "acmecorp 메모\n");
    f.index("ws");
    let index_before = f.index_bytes("ws");
    let checksum = f.manifest("ws")["index_checksum"].clone();
    let path = f.root.join("rust.md");
    let later = fs::metadata(&path).unwrap().modified().unwrap() + Duration::from_secs(5);
    set_mtime(&path, later);
    // 제외 폴더 아래 파일의 touch 도 재색인 사유가 아니다.
    let deep = f.root.join("a/b/deep.md");
    set_mtime(&deep, later);

    let out = f.ok(&[
        "search",
        "rust",
        "--corpus",
        "t",
        "--json",
        "--refresh",
        "never",
    ]);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["index_stale"], Value::Null, "{r}");
    assert_eq!(r["refreshed"], false);
    assert!(String::from_utf8_lossy(&out.stderr).contains("최신으로 본다"));
    let stat = |m: &Value| {
        m["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["path"] == "rust.md")
            .unwrap()["mtime_ns"]
            .clone()
    };
    let before = stat(&f.manifest("ws"));

    let out = f.ok(&["search", "rust", "--corpus", "t", "--json"]);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["refreshed"], false);
    assert_eq!(r["index_stale"], Value::Null);
    assert_eq!(r["hits"][0]["stale"], false);
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(stderr.contains("파일 2개의 크기·mtime 만"), "{stderr}");
    assert_ne!(
        stat(&f.manifest("ws")),
        before,
        "manifest 의 mtime 을 고쳤다"
    );
    assert_eq!(f.index_bytes("ws"), index_before);
    assert_eq!(f.manifest("ws")["index_checksum"], checksum);
    assert!(f.pair_matches("ws"));
    // 다음 질의는 그냥 최신이다.
    let out = f.ok(&["search", "rust", "--corpus", "t", "--json"]);
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // 내용 제외로 빠졌던 파일의 touch 는 판단이 바뀔 수 있으므로 재색인한다.
    let excluded = f.root.join("excluded.md");
    set_mtime(&excluded, later + Duration::from_secs(5));
    assert_eq!(f.search("rust", &[])["refreshed"], true);
    // 내용이 바뀐 stat 변경은 재색인한다.
    f.write(
        "rust.md",
        "# Rust\n\nRust 로 만든 검색 엔진이다!\nBM25 를 쓴다.\n",
    );
    let r = f.search("rust", &["--refresh", "never"]);
    assert_eq!(r["index_stale"]["changed"], 1);
    assert_eq!(f.search("rust", &[])["refreshed"], true);
}

#[test]
fn broken_pair_is_stale() {
    let f = Fixture::new();
    basic(&f);
    f.index("ws");
    // manifest 의 index_checksum 을 바꾼다.
    let manifest_path = f.cache().join("manifest-ws.json");
    let mut manifest = f.manifest("ws");
    manifest["index_checksum"] = Value::String("0".repeat(64));
    fs::write(&manifest_path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let out = f.run(&["search", "rust", "--corpus", "t", "--refresh", "never"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("짝이 깨졌다"));
    let r = f.search("rust", &[]);
    assert_eq!(r["refreshed"], true);
    assert!(f.pair_matches("ws"));

    // 색인만 다른 말뭉치의 것으로 바꾼다(체크섬은 맞는 정상 파일).
    let other = index::build_bytes(&Analyzer::new(Arm::Ws).unwrap(), &[("x", "rust")], 1).unwrap();
    fs::write(f.cache().join("index-ws.idx"), other).unwrap();
    assert!(!f.pair_matches("ws"));
    assert!(
        !f.run(&["search", "rust", "--corpus", "t", "--refresh", "never"])
            .status
            .success()
    );
    assert_eq!(f.search("rust", &[])["refreshed"], true);

    // 색인 파일이 깨졌으면(체크섬 불일치) auto 는 다시 만든다.
    let mut bytes = f.index_bytes("ws");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(f.cache().join("index-ws.idx"), bytes).unwrap();
    assert!(
        !f.run(&["search", "rust", "--corpus", "t", "--refresh", "never"])
            .status
            .success()
    );
    assert_eq!(f.search("rust", &[])["refreshed"], true);
}

#[test]
fn missing_index_under_never_is_an_error() {
    let f = Fixture::new();
    basic(&f);
    let out = f.run(&["search", "rust", "--corpus", "t", "--refresh", "never"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("색인이 없다"));
}

/// 크기·mtime 은 그대로인데 내용이 바뀌면 말뭉치 수준에서는 최신이지만 그 hit 는 stale 이다.
#[test]
fn hit_level_stale_catches_same_size_same_mtime_edits() {
    let f = Fixture::new();
    basic(&f);
    f.write("same.md", "rust alpha\n");
    f.index("ws");
    let path = f.root.join("same.md");
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    f.write("same.md", "rust omega\n");
    set_mtime(&path, mtime);
    for refresh in ["never", "auto"] {
        let r = f.search("rust", &["--refresh", refresh]);
        assert_eq!(r["index_stale"], Value::Null);
        assert_eq!(r["refreshed"], false);
        let hit = r["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["path"].as_str().unwrap().ends_with("same.md"))
            .unwrap();
        assert_eq!(hit["stale"], true);
        // snippet 은 지금 파일에서 낸다.
        assert_eq!(hit["snippet"], "rust omega");
    }
    // 크기가 바뀌는 수정도 never 에서 hit 에 stale 이 붙는다.
    f.write("rust.md", "Rust 만 남았다\n");
    let r = f.search("rust", &["--refresh", "never"]);
    let hit = r["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["path"].as_str().unwrap().ends_with("/rust.md"))
        .unwrap();
    assert_eq!(hit["stale"], true);
    assert_eq!(hit["snippet"], "Rust 만 남았다");
}

/// snippet = 원본 바이트 [s, e)(잘린 긴 줄은 `…` 를 뺀 부분), line_range 는 그 바이트를 덮는 줄.
fn check_hit_ranges(hit: &Value) {
    let path = hit["path"].as_str().unwrap();
    let bytes = fs::read(path).unwrap();
    let snippet = hit["snippet"].as_str().unwrap();
    if hit["byte_range"].is_null() {
        assert_eq!(snippet, "");
        assert!(hit["line_range"].is_null());
        return;
    }
    let s = hit["byte_range"][0].as_u64().unwrap() as usize;
    let e = hit["byte_range"][1].as_u64().unwrap() as usize;
    let inner = snippet.strip_prefix('…').unwrap_or(snippet);
    let inner = inner.strip_suffix('…').unwrap_or(inner);
    assert_eq!(&bytes[s..e], inner.as_bytes(), "{path}");
    assert!(snippet.chars().count() <= 320);
    // 1부터 세는 줄: s 가 있는 줄과 e 가 있는 줄.
    let line_of = |at: usize| bytes[..at].iter().filter(|&&b| b == b'\n').count() + 1;
    let a = hit["line_range"][0].as_u64().unwrap() as usize;
    let b = hit["line_range"][1].as_u64().unwrap() as usize;
    assert_eq!(a, line_of(s), "{path}");
    assert_eq!(b, line_of(e), "{path}");
}

#[test]
fn ranges_slice_the_original_bytes() {
    let f = Fixture::new();
    f.write(
        "crlf.md",
        "# 제목\r\n\r\n첫 줄\r\n찾는 needle 줄\r\n끝 줄\r\n",
    );
    f.write("bom.md", "\u{feff}needle 로 시작\n둘째 줄");
    f.write("bom-crlf.md", "\u{feff}앞\r\nneedle\r\n");
    f.write("needle.md", "");
    f.write("no-newline.md", "첫째\n둘째 needle");
    f.write(
        "long.md",
        format!(
            "짧은 줄\n{} needle {}\n끝\n",
            "가나다 ".repeat(120),
            "라마바 ".repeat(120)
        ),
    );
    f.write("only-title-needle.md", "본문에는 없다\n둘째 줄\n");
    let r = f.search("needle", &["-k", "50"]);
    let hits = r["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 7);
    for hit in hits {
        check_hit_ranges(hit);
    }
    let by = |name: &str| {
        hits.iter()
            .find(|h| h["path"].as_str().unwrap().ends_with(&format!("/{name}")))
            .unwrap()
    };
    assert_eq!(by("crlf.md")["snippet"], "찾는 needle 줄\r\n끝 줄");
    assert_eq!(by("crlf.md")["line_range"], serde_json::json!([4, 5]));
    assert_eq!(by("crlf.md")["heading_path"], serde_json::json!(["제목"]));
    assert_eq!(by("bom.md")["byte_range"][0], 3);
    assert_eq!(by("bom.md")["line_range"], serde_json::json!([1, 2]));
    assert_eq!(by("bom-crlf.md")["snippet"], "needle");
    assert_eq!(by("needle.md")["snippet"], "", "빈 파일");
    assert_eq!(by("no-newline.md")["snippet"], "둘째 needle");
    let long = by("long.md")["snippet"].as_str().unwrap();
    assert!(long.starts_with('…') && long.ends_with('…') && long.contains("needle"));
    assert_eq!(long.chars().count(), 320);
    // 파일 이름에서만 맞았으면 본문 첫 창이다.
    assert_eq!(
        by("only-title-needle.md")["snippet"],
        "본문에는 없다\n둘째 줄"
    );
    assert_eq!(
        by("only-title-needle.md")["line_range"],
        serde_json::json!([1, 2])
    );
}

#[test]
fn heading_paths() {
    let f = Fixture::new();
    f.write(
        "nested.md",
        "# 하나\n## 둘\n### 셋\n본문 target\n## 넷\n다른 줄\n",
    );
    f.write(
        "fence.md",
        "# 진짜\n```sh\n# 주석은 헤딩이 아니다\ntarget 이 코드 안에\n```\n",
    );
    f.write(
        "front.md",
        "---\ntitle: x\n# 이것도 아니다\n---\n본문 target\n",
    );
    f.write("plain.md", "헤딩 없는 target 파일\n");
    // 리뷰 재현: setext 절 아래 hit 와 HTML 주석 안의 `#` 줄.
    f.write(
        "setext.md",
        format!(
            "# 문서\n\nSetext Section\n---\n{}본문 target\n",
            "채움 줄\n".repeat(80)
        ),
    );
    f.write(
        "comment.md",
        "<!--\n# html comment heading\n-->\n본문 target\n",
    );
    let r = f.search("target", &[]);
    let by = |name: &str| {
        r["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["path"].as_str().unwrap().ends_with(&format!("/{name}")))
            .unwrap()
            .clone()
    };
    assert_eq!(
        by("nested.md")["heading_path"],
        serde_json::json!(["하나", "둘", "셋"])
    );
    assert_eq!(by("nested.md")["line_range"][0], 4);
    assert_eq!(by("fence.md")["heading_path"], serde_json::json!(["진짜"]));
    assert_eq!(by("front.md")["heading_path"], serde_json::json!([]));
    assert_eq!(by("plain.md")["heading_path"], serde_json::json!([]));
    assert_eq!(
        by("setext.md")["heading_path"],
        serde_json::json!(["문서", "Setext Section"])
    );
    assert_eq!(by("comment.md")["heading_path"], serde_json::json!([]));
}

#[test]
fn secret_lines_never_reach_the_output() {
    let f = Fixture::new();
    let secret = "deploy password: Xy7pQ2rT9vW4zK8mN3bL";
    f.write(
        "ops.md",
        format!("# 배포\ndeploy 절차\n{secret}\n다음 deploy 단계\n"),
    );
    f.write("short.md", format!("{secret}\n"));
    for arm in ARMS {
        let out = f.ok(&[
            "search",
            "deploy password",
            "--corpus",
            "t",
            "--json",
            "--arm",
            arm,
            "--explain",
        ]);
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(!text.contains("Xy7pQ2rT9vW4zK8mN3bL"), "{arm}: {text}");
        let human = String::from_utf8(
            f.ok(&["search", "deploy password", "--corpus", "t", "--arm", arm])
                .stdout,
        )
        .unwrap();
        assert!(!human.contains("Xy7pQ2rT9vW4zK8mN3bL"), "{arm}");
    }
}

/// 테스트 값: 고정 시드 splitmix64 로 만든 영숫자 `len` 자. 무작위 조각 규칙을 만족할 때까지 시드를 올린다.
/// 실제 비밀처럼 보이는 상수를 소스에 두지 않으려는 것이다.
fn random_value(seed: u64, len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    (seed..)
        .map(|s| {
            let mut state = s;
            (0..len)
                .map(|_| {
                    state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                    let mut z = state;
                    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                    z ^= z >> 31;
                    char::from(ALPHABET[(z % 62) as usize])
                })
                .collect::<String>()
        })
        .find(|v| hapax_cli::secret::random_pieces(v) == 1)
        .unwrap()
}

/// 비밀 줄(판 3)은 색인에도 출력에도 없다. 값으로 질의해도, 그 줄의 다른 낱말로 질의해도 hit 가 없고, 모든 문서를
/// 맞히는 질의의 snippet·헤딩 경로에도 값이 없다. 앞의 넷(라벨 아래 값, 펜스 안 값, URL 인코딩 Bearer, 따옴표 값)과
/// 새 넷(한 줄의 클라이언트 시크릿 둘, 웹훅 경로의 무작위 조각, 문장 안 무작위 값, `AWS_SECRET_ACCESS_KEY=`),
/// 2차 재확인에서 나온 둘(표 한 칸의 값, URL 쿼리 값)이다.
#[test]
fn secret_lines_are_neither_indexed_nor_shown() {
    let f = Fixture::new();
    // 윗줄 라벨로만 걸리는 값(숫자·대문자 없음)
    let label_value = "qwertzuiopasdfghjklyxcvbnm";
    let fence_value = "mnbvcxylkjhgfdsapoiuztrewq";
    let bearer_value = random_value(11, 24);
    let quoted_value = random_value(12, 24);
    let client_id = random_value(13, 34);
    let client_secret = random_value(14, 50);
    let hook_value = random_value(15, 24);
    let inline_value = random_value(16, 40);
    let aws_value = random_value(17, 40);
    let table_value = random_value(18, 24);
    let query_value = random_value(19, 24);
    f.write(
        "label.md",
        format!("# 접속\n공통 rust\nAPI token:\n{label_value}\n다음 rust 줄\n"),
    );
    f.write(
        "fence.md",
        format!("접속 토큰:\n\n```\n{fence_value}\n```\nrust 공통 끝\n"),
    );
    f.write(
        "bearer.md",
        format!("rust 공통 호출\ncurl -H Authorization%3A%20Bearer%20{bearer_value}\n"),
    );
    f.write(
        "quoted.md",
        format!("## \"{quoted_value}\"\nrust 공통 따옴표\n"),
    );
    f.write(
        "client.md",
        format!("rust 공통 앱 설정\n클라이언트 시크릿 ID {client_id} 클라이언트 시크릿 {client_secret}\n"),
    );
    f.write(
        "hook.md",
        format!(
            "rust 공통 알림\nSlack 웹훅 https://hooks.example.com/services/T0AAAAAAA/B0BBBBBBB/{hook_value}\n"
        ),
    );
    f.write(
        "inline.md",
        format!("rust 공통 메모\n어제 받은 값 {inline_value} 을 넣어 두었다\n"),
    );
    f.write(
        "aws.md",
        format!("rust 공통 환경\nAWS_SECRET_ACCESS_KEY={aws_value}\n"),
    );
    f.write(
        "table.md",
        format!("rust 공통 표\n| 이름 | 값 |\n|---|---|\n| zebra | {table_value} |\n"),
    );
    f.write(
        "query.md",
        format!("rust 공통 콜백\n[x](https://h.example/cb?code={query_value}&zebra=1)\n"),
    );
    let values = [
        label_value,
        fence_value,
        &bearer_value,
        &quoted_value,
        &client_id,
        &client_secret,
        &hook_value,
        &inline_value,
        &aws_value,
        &table_value,
        &query_value,
    ];
    for arm in ARMS {
        for value in values {
            // ws 는 40바이트 이상 낱말을 버리므로 긴 값은 질의가 단어 없음 오류로 끝난다. 그것도 못 찾는 것이다.
            let out = f.run(&["search", value, "--corpus", "t", "--json", "--arm", arm]);
            if out.status.success() {
                let r: Value = serde_json::from_slice(&out.stdout).unwrap();
                assert!(r["hits"].as_array().unwrap().is_empty(), "{arm}: {r}");
            } else {
                assert!(
                    String::from_utf8_lossy(&out.stderr).contains("단어가 남지 않는다"),
                    "{arm}"
                );
            }
        }
        // 줄의 다른 낱말로도 그 줄은 찾을 수 없다.
        for word in ["authorization", "클라이언트", "hooks", "어제", "zebra"] {
            let r = f.search(word, &["--arm", arm]);
            assert!(
                r["hits"].as_array().unwrap().is_empty(),
                "{arm} {word}: {r}"
            );
        }
        let out = f.ok(&[
            "search",
            "rust 공통",
            "--corpus",
            "t",
            "--json",
            "--arm",
            arm,
            "--explain",
        ]);
        let text = String::from_utf8(out.stdout).unwrap();
        let r: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(r["hits"].as_array().unwrap().len(), 10, "{arm}");
        let human = String::from_utf8(
            f.ok(&["search", "rust 공통", "--corpus", "t", "--arm", arm])
                .stdout,
        )
        .unwrap();
        for value in values {
            assert!(!text.contains(value), "{arm}: {text}");
            assert!(!human.contains(value), "{arm}");
        }
        // core 는 `AWS_SECRET_ACCESS_KEY=` 줄만 잡는다(열쇠 낱말 secret·access_key). 나머지 아홉은 CLI 판정이다.
        assert_eq!(f.manifest(arm)["counts"]["redacted_lines"], 1);
        assert_eq!(f.manifest(arm)["counts"]["redacted_lines_extra"], 9);
    }
}

/// 비밀이 아닌 경로·URL·파일 이름·커밋 해시 줄은 색인되고 snippet 에도 나온다. `tokenizer` 는 열쇠 낱말
/// `token` 이 아니므로 그 아래의 경로 줄도 남는다.
#[test]
fn paths_urls_names_and_hashes_are_kept() {
    let f = Fixture::new();
    let hash = "1a695b5c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a";
    let cases = [
        (
            "path.md",
            "절대 경로\n/home/u/proj/crates/hapax-core/src/analysis.rs\n",
            "analysis",
            "/home/u/proj/crates/hapax-core/src/analysis.rs",
        ),
        (
            "url.md",
            "PR 주소\nhttps://github.com/org/repo/pull/123\n",
            "github",
            "https://github.com/org/repo/pull/123",
        ),
        (
            "name.md",
            "리뷰 노트 파일\n2026-12-09-W2-cli-review-notes.md\n",
            "review",
            "2026-12-09-W2-cli-review-notes.md",
        ),
        (
            "tokenizer.md",
            "tokenizer 를 바꾼 파일\ncrates/hapax-core/src/lexicon.rs\n",
            "lexicon",
            "crates/hapax-core/src/lexicon.rs",
        ),
        // ws 는 40바이트 이상 낱말을 버리므로 해시로는 찾지 않고 윗줄 낱말로 찾는다. 해시 줄이 색인 글에 남았는지는
        // 아래 `redacted_lines_extra` 가 0 인 것으로 본다.
        (
            "hash.md",
            "고친 커밋 메모\n1a695b5c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a\n",
            "메모",
            hash,
        ),
    ];
    for (file, body, _, _) in cases {
        f.write(file, body);
    }
    for arm in ARMS {
        for (file, _, query, line) in cases {
            let r = f.search(query, &["--arm", arm]);
            let hit = r["hits"]
                .as_array()
                .unwrap()
                .iter()
                .find(|h| h["path"].as_str().unwrap().ends_with(file))
                .unwrap_or_else(|| panic!("{arm} {query}: {r}"));
            assert!(
                hit["snippet"].as_str().unwrap().contains(line),
                "{arm} {query}: {hit}"
            );
        }
        assert_eq!(
            f.manifest(arm)["counts"]["redacted_lines_extra"],
            0,
            "{arm}"
        );
    }
}

/// 읽기 규칙 판(core 읽기·CLI 비밀 판정)이 manifest 와 다르면 분석이 바뀐 것처럼 다룬다: auto 는 다시 만들고
/// never 는 오류다. 판 필드가 없는 옛 manifest 도 그렇다.
#[test]
fn read_rule_revisions_are_checked() {
    let f = Fixture::new();
    basic(&f);
    f.index("ws");
    let manifest = f.manifest("ws");
    let current = [
        ("read_rules", hapax_core::corpus::READ_RULES_REVISION),
        ("secret_rules", hapax_cli::secret::SECRET_RULES_REVISION),
    ];
    for (field, revision) in current {
        assert_eq!(manifest[field], revision);
    }
    let manifest_path = f.cache().join("manifest-ws.json");
    for (field, revision) in current {
        for value in [None, Some(99)] {
            let mut old = manifest.clone();
            match value {
                None => {
                    old.as_object_mut().unwrap().remove(field);
                }
                Some(v) => old[field] = Value::from(v),
            }
            fs::write(&manifest_path, serde_json::to_vec(&old).unwrap()).unwrap();
            let out = f.run(&["search", "rust", "--corpus", "t", "--refresh", "never"]);
            assert!(!out.status.success(), "{field} {value:?}");
            assert!(out.stdout.is_empty());
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("읽기 규칙 판"),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let r = f.search("rust", &[]);
            assert_eq!(r["refreshed"], true, "{field} {value:?}");
            assert_eq!(f.manifest("ws")[field], revision);
        }
    }
}

/// 잘못된 질의(빈 질의, 4 KiB 초과, 분석 뒤 단어 0개)는 신선도 확인·재색인 전에 오류로 끝난다. 색인이 없거나
/// 낡았어도 만들지 않는다.
#[test]
fn bad_queries_fail_before_any_reindex() {
    let f = Fixture::new();
    basic(&f);
    let long = "가".repeat(2000);
    for query in ["", "   ", "!!!", long.as_str()] {
        let out = f.run(&["search", query, "--corpus", "t", "--json"]);
        assert!(!out.status.success(), "{query:?}");
        assert!(out.stdout.is_empty());
        assert!(!f.cache().join("index-ws.idx").exists(), "{query:?}");
    }
    f.index("ws");
    let before = f.index_bytes("ws");
    f.write("new.md", "rust 새 노트\n");
    for query in ["", "!!!", long.as_str()] {
        let out = f.run(&["search", query, "--corpus", "t"]);
        assert!(!out.status.success());
        assert!(
            !String::from_utf8_lossy(&out.stderr).contains("다시 만들었다"),
            "{query:?}"
        );
    }
    assert_eq!(f.index_bytes("ws"), before);
}

#[test]
fn boundaries() {
    let f = Fixture::new();
    basic(&f);
    for k in ["0", "51", "x"] {
        assert!(
            !f.run(&["search", "rust", "--corpus", "t", "-k", k])
                .status
                .success(),
            "{k}"
        );
    }
    assert_eq!(
        f.search("rust", &["-k", "50"])["hits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(
        f.search("사전에없는낱말", &[])["hits"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    for empty in ["", "   "] {
        let out = f.run(&["search", empty, "--corpus", "t"]);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("빈 질의"));
    }
    assert!(!f.run(&["search", "!!!", "--corpus", "t"]).status.success());
    assert!(
        !f.run(&["search", "rust", "--corpus", "없는말뭉치"])
            .status
            .success()
    );
    assert!(
        !f.run(&["search", "rust", "--corpus", "../t"])
            .status
            .success()
    );
    assert!(
        !f.run(&["search", "rust", "--corpus", "t", "--b", "1.5"])
            .status
            .success()
    );
}

/// 리뷰 재현: 헤딩 한 줄이 10만 자여도 hit 가 사라지지 않는다(헤딩 200자, 경로 1 KiB 로 자른다).
#[test]
fn a_huge_heading_does_not_empty_the_response() {
    let f = Fixture::new();
    f.write(
        "huge.md",
        format!("# {}\nhugezebra line\n", "H".repeat(100_000)),
    );
    f.write("other.md", "zebra 다른 노트\n");
    let r = f.search("hugezebra zebra", &["-k", "3"]);
    assert_eq!(r["truncated"], false);
    let hits = r["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2, "{r}");
    assert!(hits[0]["path"].as_str().unwrap().ends_with("/huge.md"));
    let heading = hits[0]["heading_path"][0].as_str().unwrap();
    assert_eq!(heading.chars().count(), 200);
    assert!(heading.ends_with('…'));
    assert_eq!(hits[0]["snippet"], "hugezebra line");
}

/// 2차 재확인 새 발견 1: 서로 다른 단어 수백 개짜리 질의와 `--explain` 에서도, 맞는 문서가 있으면 `hits` 가 비지
/// 않는다. hit 하나의 explain 이 64 KiB 를 넘으면 explain 을 버리고(`explain_dropped`) hit 를 낸다.
#[test]
fn many_term_explain_queries_keep_their_hits() {
    let f = Fixture::new();
    // 서로 다른 세 글자 낱말 1,000개: 질의는 4 KiB 아래, explain 은 hit 하나에 70 KiB 쯤이다.
    let words: Vec<String> = (0..1000u32)
        .map(|i| {
            [i / 676, i / 26 % 26, i % 26]
                .iter()
                .map(|&d| char::from(b'a' + u8::try_from(d).unwrap()))
                .collect()
        })
        .collect();
    for j in 0..25 {
        f.write(
            &format!("doc{j:02}.md"),
            format!("{} 노트\n", words[j * 40..j * 40 + 3].join(" ")),
        );
    }
    let query = words.join(" ");
    assert!(query.len() <= 4096);
    for arm in ARMS {
        for k in ["1", "20"] {
            let out = f.ok(&[
                "search",
                &query,
                "--corpus",
                "t",
                "--json",
                "--arm",
                arm,
                "-k",
                k,
                "--explain",
            ]);
            assert!(out.stdout.len() <= 64 * 1024);
            let r: Value = serde_json::from_slice(&out.stdout).unwrap();
            let hits = r["hits"].as_array().unwrap();
            assert_eq!(hits.len(), k.parse::<usize>().unwrap(), "{arm} {k}");
            assert_eq!(r["explain_dropped"], true, "{arm} {k}");
            assert_eq!(r["truncated"], false, "{arm} {k}");
            assert!(hits.iter().all(|h| h["explain"].is_null()), "{arm} {k}");
        }
        // 단어가 적으면 explain 을 그대로 낸다.
        let r = f.search(&words[..10].join(" "), &["--arm", arm, "--explain"]);
        assert_eq!(r["explain_dropped"], false, "{arm}");
        assert_eq!(
            r["hits"][0]["explain"].as_array().unwrap().len(),
            10,
            "{arm}"
        );
    }
}

#[test]
fn responses_over_64_kib_are_truncated() {
    let f = Fixture::new();
    // 제어 문자는 JSON 에서 6바이트(\u0001)가 되어 hit 하나가 2 KiB 가까이 된다.
    let filler = "\u{1}".repeat(400);
    for i in 0..60 {
        f.write(&format!("big{i:02}.md"), format!("needle{filler}\n"));
    }
    let out = f.ok(&[
        "search",
        "needle",
        "--corpus",
        "t",
        "--json",
        "-k",
        "50",
        "--explain",
    ]);
    assert!(out.stdout.len() <= 64 * 1024);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["truncated"], true);
    let n = r["hits"].as_array().unwrap().len();
    assert!(n > 0 && n < 50, "{n}");
    let small = f.search("needle", &["-k", "3"]);
    assert_eq!(small["truncated"], false);
}

#[cfg(unix)]
#[test]
fn non_utf8_files_and_symlinks_are_skipped() {
    let f = Fixture::new();
    basic(&f);
    f.write(
        "latin1.md",
        [b'r', b'u', b's', b't', b' ', 0xC0, 0xFF, b'\n'],
    );
    std::os::unix::fs::symlink(f.root.join("rust.md"), f.root.join("link.md")).unwrap();
    let outside = f.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("o.md"), "rust 밖\n").unwrap();
    std::os::unix::fs::symlink(&outside, f.root.join("linked-dir")).unwrap();
    let r = f.search("rust", &[]);
    let found = paths(&r);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].ends_with("/rust.md"));
    let counts = &f.manifest("ws")["counts"];
    assert_eq!(counts["skipped_non_utf8"], 1);
    assert_eq!(counts["skipped_links"], 2);
}

/// 읽을 수 없는 하위 폴더와 UTF-8 이 아닌 이름은 말뭉치 전체를 멈추지 않는다. 건너뛰고 세며, 그 수가 바뀌면
/// 낡은 것으로 본다.
#[cfg(unix)]
#[test]
fn unreadable_dirs_and_non_utf8_names_are_skipped_and_counted() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    basic(&f);
    fs::write(f.root.join(OsStr::from_bytes(b"\xff.md")), "rust 하나\n").unwrap();
    fs::write(f.root.join(OsStr::from_bytes(b"\xfe.md")), "rust 둘\n").unwrap();
    f.write("locked/hidden.md", "rust 잠김\n");
    let locked = f.root.join("locked");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::read_dir(&locked).is_ok() {
        // root 로 돌면 권한이 막지 않는다. 이름 쪽만 본다.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let blocked = fs::read_dir(&locked).is_err();
    let r = f.search("rust", &[]);
    assert_eq!(paths(&r).len(), 1, "{:?}", paths(&r));
    let counts = f.manifest("ws")["counts"].clone();
    assert_eq!(counts["skipped_non_utf8_names"], 2);
    assert_eq!(counts["skipped_unreadable_dirs"], usize::from(blocked));
    // never 도 걷기에서 멈추지 않는다.
    let r = f.search("rust", &["--refresh", "never"]);
    assert_eq!(r["index_stale"], Value::Null);
    if blocked {
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let r = f.search("rust", &["--refresh", "never"]);
        assert_eq!(r["index_stale"]["skipped"], true, "{r}");
        let r = f.search("rust", &[]);
        assert_eq!(r["refreshed"], true);
        assert_eq!(paths(&r).len(), 2);
    }
}

/// 리뷰 재현: 색인한 파일(또는 그 위 폴더)을 루트 밖으로 가는 링크로 바꾸고 never 로 검색해도 링크 대상의 글은
/// 나오지 않는다. 그 hit 는 stale 이고 snippet 은 비며 범위는 null 이다.
#[cfg(unix)]
#[test]
fn hit_reads_do_not_follow_links_out_of_the_root() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    f.write("sec.md", "linkzebra 원래 노트\n");
    f.write("d/inner.md", "linkzebra 폴더 안 노트\n");
    f.write("keep.md", "linkzebra 남는 노트\n");
    f.index("ws");
    let outside = f.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("outside.txt"), "linkzebra 루트 밖 비공개 글\n").unwrap();
    fs::write(outside.join("inner.md"), "linkzebra 루트 밖 폴더 글\n").unwrap();
    fs::remove_file(f.root.join("sec.md")).unwrap();
    symlink(outside.join("outside.txt"), f.root.join("sec.md")).unwrap();
    fs::remove_dir_all(f.root.join("d")).unwrap();
    symlink(&outside, f.root.join("d")).unwrap();
    let r = f.search("linkzebra", &["--refresh", "never"]);
    assert!(!r.to_string().contains("루트 밖"), "{r}");
    let hits = r["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 3);
    for hit in hits {
        let path = hit["path"].as_str().unwrap();
        if path.ends_with("/keep.md") {
            assert_eq!(hit["stale"], false);
            continue;
        }
        assert_eq!(hit["stale"], true, "{path}");
        assert_eq!(hit["snippet"], "", "{path}");
        assert_eq!(hit["line_range"], Value::Null);
        assert_eq!(hit["byte_range"], Value::Null);
    }
    // auto 는 링크를 걷지 않으므로 그 둘을 뺀다.
    let r = f.search("linkzebra", &[]);
    assert_eq!(paths(&r).len(), 1);
}

/// manifest 의 경로가 평범한 상대 경로가 아니면(`..`·절대 경로) 쓸 수 없는 manifest 다: never 는 오류, auto 는
/// 다시 만든다. 루트가 설정과 다른 manifest 도 그렇다.
#[test]
fn manifest_paths_must_be_plain_relative() {
    let f = Fixture::new();
    basic(&f);
    f.index("ws");
    let manifest_path = f.cache().join("manifest-ws.json");
    let original = f.manifest("ws");
    let outside = f.dir.join("outside.md");
    fs::write(&outside, "rust 밖\n").unwrap();
    let bad_paths = [
        "../outside.md".to_owned(),
        outside.to_string_lossy().into_owned(),
    ];
    for bad in &bad_paths {
        let mut m = original.clone();
        let entry = m["files"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|e| e["path"] == "rust.md")
            .unwrap();
        entry["path"] = Value::String(bad.clone());
        fs::write(&manifest_path, serde_json::to_vec(&m).unwrap()).unwrap();
        let out = f.run(&[
            "search",
            "rust",
            "--corpus",
            "t",
            "--json",
            "--refresh",
            "never",
        ]);
        assert!(!out.status.success(), "{bad}");
        assert!(out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains("평범한 상대 경로"));
        let r = f.search("rust", &[]);
        assert_eq!(r["refreshed"], true);
        assert!(!r.to_string().contains("rust 밖"));
    }
    let mut m = f.manifest("ws");
    m["root"] = Value::String(f.dir.to_string_lossy().into_owned());
    fs::write(&manifest_path, serde_json::to_vec(&m).unwrap()).unwrap();
    let out = f.run(&["search", "rust", "--corpus", "t", "--refresh", "never"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("루트가 설정과 다르다"));
    assert_eq!(f.search("rust", &[])["refreshed"], true);
}

/// 여러 프로세스가 동시에 재색인해도 색인·manifest 짝이 맞는다.
#[test]
fn concurrent_reindex_keeps_the_pair() {
    let f = Fixture::new();
    for i in 0..200 {
        f.write(
            &format!("n{i:03}.md"),
            format!("노트 {i} rust 검색 {}\n", "본문 ".repeat(i % 13)),
        );
    }
    for round in 0..3 {
        f.write("changing.md", format!("바뀌는 노트 {round} rust\n"));
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..6)
                .map(|i| {
                    let f = &f;
                    scope.spawn(move || {
                        if i % 2 == 0 {
                            f.run(&["index", "--corpus", "t"])
                        } else {
                            f.run(&["search", "rust", "--corpus", "t", "--json"])
                        }
                    })
                })
                .collect();
            for handle in handles {
                let out = handle.join().unwrap();
                assert!(
                    out.status.success(),
                    "{}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        });
        assert!(f.pair_matches("ws"), "round {round}");
        let r = f.search("rust", &["--refresh", "never"]);
        assert_eq!(r["index_stale"], Value::Null, "round {round}");
        let index = Index::open(&f.cache().join("index-ws.idx")).unwrap();
        assert_eq!(index.num_docs(), 201);
    }
    // 남은 임시 파일이 없다.
    let leftovers: Vec<_> = fs::read_dir(f.cache())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

/// 말뭉치 캐시 폴더는 0700, manifest·잠금·색인은 0600 이다. 이미 있던 넓은 폴더·잠금 파일은 좁힌다.
#[cfg(unix)]
#[test]
fn cache_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    basic(&f);
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    fs::create_dir_all(f.cache()).unwrap();
    fs::set_permissions(f.cache(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(f.cache().join(".lock"), "").unwrap();
    fs::set_permissions(f.cache().join(".lock"), fs::Permissions::from_mode(0o644)).unwrap();
    f.search("rust", &[]);
    assert_eq!(mode(&f.cache()), 0o700);
    for name in [".lock", "manifest-ws.json", "index-ws.idx"] {
        assert_eq!(mode(&f.cache().join(name)), 0o600, "{name}");
    }
    // 처음 만드는 캐시는 처음부터 0700 이다.
    let g = Fixture::new();
    basic(&g);
    g.search("rust", &["--refresh", "auto"]);
    assert_eq!(mode(&g.cache()), 0o700);
}

/// 재색인을 시작할 때 쓰다가 죽은 프로세스가 남긴 임시 파일을 지운다. 다른 파일은 건드리지 않는다.
#[test]
fn reindex_removes_leftover_temporary_files() {
    let f = Fixture::new();
    basic(&f);
    f.index("ws");
    let leftovers = [".index-ws.idx.tmp-999999", ".manifest-ws.json.tmp-999998"];
    for name in leftovers {
        fs::write(f.cache().join(name), "반쯤 쓴 것").unwrap();
    }
    fs::write(f.cache().join("keep.txt"), "남는다").unwrap();
    // 최신이면 재색인하지 않으므로 그대로다.
    f.search("rust", &[]);
    assert!(f.cache().join(leftovers[0]).exists());
    f.write("new.md", "rust 새 노트\n");
    assert_eq!(f.search("rust", &[])["refreshed"], true);
    for name in leftovers {
        assert!(!f.cache().join(name).exists(), "{name}");
    }
    assert!(f.cache().join("keep.txt").exists());
}

/// `--arm` 기본값은 m-mixed 다(`search`·`index`, 도움말). 옛 기본값(ws) 색인만 있으면 첫 auto 질의가 m-mixed 색인을
/// 새로 만들고(전체) ws 색인은 그대로 둔다. never 는 m-mixed 색인이 없다는 오류로 끝나고 그 arm 을 안내한다.
#[test]
fn default_arm_is_m_mixed() {
    let f = Fixture::with_cli_default();
    basic(&f);
    f.index("ws");
    let ws_index = f.index_bytes("ws");
    let ws_manifest = manifest_without_time(&f, "ws");

    let out = f.run(&["search", "rust", "--corpus", "t", "--refresh", "never"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("색인이 없다"), "{stderr}");
    assert!(stderr.contains("--arm m-mixed"), "{stderr}");

    let r = f.search("rust", &[]);
    assert_eq!(r["arm"], "m-mixed");
    assert_eq!(r["refresh_kind"], "full");
    assert!(!paths(&r).is_empty());
    assert_eq!(f.manifest("m-mixed")["arm"], "m-mixed");
    assert_eq!(f.index_bytes("ws"), ws_index, "ws 색인은 그대로다");
    assert_eq!(manifest_without_time(&f, "ws"), ws_manifest);
    assert_eq!(
        f.search("rust", &["--arm", "ws"])["refresh_kind"],
        Value::Null
    );

    let report: Value =
        serde_json::from_slice(&f.ok(&["index", "--corpus", "t", "--json"]).stdout).unwrap();
    assert_eq!(report["arm"], "m-mixed");
    for command in ["search", "index", "mcp"] {
        let help = String::from_utf8(f.ok(&[command, "--help"]).stdout).unwrap();
        assert!(help.contains("[default: m-mixed]"), "{command}: {help}");
    }
}

/// 기본값(m-mixed) 색인이 아예 없고 다른 arm 의 색인이 있으면 `--refresh never` 오류가 그 색인을 알려 준다. 기본값이
/// 아닌 arm 을 골랐거나, 다른 색인이 없거나, 기본값 색인이 있지만 쓸 수 없을 때는 붙이지 않는다.
#[test]
fn never_points_at_other_arm_indexes_when_the_default_is_missing() {
    let f = Fixture::with_cli_default();
    basic(&f);
    let never = |extra: &[&str]| -> String {
        let mut args = vec!["search", "rust", "--corpus", "t", "--refresh", "never"];
        args.extend_from_slice(extra);
        let out = f.run(&args);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    const HINT: &str = "기본값이 m-mixed 로 바뀌었다";

    let stderr = never(&[]);
    assert!(stderr.contains("색인이 없다"), "{stderr}");
    assert!(!stderr.contains(HINT), "다른 색인이 없다: {stderr}");

    f.index("ws");
    let stderr = never(&[]);
    assert!(stderr.contains("--arm m-mixed` 로 만들거나"), "{stderr}");
    assert!(
        stderr.contains(&format!("{HINT}. 있는 색인은 `--arm ws` 로 쓸 수 있다")),
        "{stderr}"
    );
    assert!(!stderr.contains("`--arm m`"), "{stderr}");
    let stderr = never(&["--arm", "m"]);
    assert!(stderr.contains("m 색인을 쓸 수 없다"), "{stderr}");
    assert!(!stderr.contains(HINT), "기본값이 아닌 arm: {stderr}");

    f.index("m");
    let stderr = never(&[]);
    assert!(
        stderr.contains("있는 색인은 `--arm ws`·`--arm m` 로 쓸 수 있다"),
        "{stderr}"
    );

    // manifest 가 없는 색인 파일은 "있는 색인"이 아니다.
    fs::remove_file(f.cache().join("manifest-m.json")).unwrap();
    let stderr = never(&[]);
    assert!(stderr.contains("있는 색인은 `--arm ws` 로"), "{stderr}");

    // 기본값 색인 파일이 있지만 manifest 가 없으면(없는 것이 아니라 쓸 수 없다) 붙이지 않는다.
    fs::write(f.cache().join("index-m-mixed.idx"), b"x").unwrap();
    let stderr = never(&[]);
    assert!(stderr.contains("색인 파일만 있다"), "{stderr}");
    assert!(!stderr.contains(HINT), "{stderr}");
    fs::remove_file(f.cache().join("index-m-mixed.idx")).unwrap();

    f.index("m-mixed");
    assert_eq!(f.search("rust", &["--refresh", "never"])["arm"], "m-mixed");
}

/// never 안내는 `never` 로 쓸 수 있는 색인만 적는다(설정이 바뀐 색인은 안내대로 해도 오류다). "기본값이 바뀌었다"는
/// `--arm` 을 주지 않았을 때만 붙인다.
#[test]
fn never_hint_lists_only_usable_indexes() {
    let f = Fixture::with_cli_default();
    basic(&f);
    let never = |extra: &[&str]| -> String {
        let mut args = vec!["search", "rust", "--corpus", "t", "--refresh", "never"];
        args.extend_from_slice(extra);
        let out = f.run(&args);
        assert_eq!(out.status.code(), Some(1));
        assert!(out.stdout.is_empty());
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    const HINT: &str = "기본값이 m-mixed 로 바뀌었다";
    const LIST: &str = "있는 색인은 `--arm ws` 로 쓸 수 있다";
    f.index("ws");

    // `--arm m-mixed` 를 직접 주면 기본값 이야기는 빼고 있는 색인만 알린다.
    let stderr = never(&["--arm", "m-mixed"]);
    assert!(stderr.contains("m-mixed 색인을 쓸 수 없다"), "{stderr}");
    assert!(stderr.contains(LIST), "{stderr}");
    assert!(!stderr.contains(HINT), "직접 준 arm: {stderr}");

    // 설정을 바꾸면 ws 색인은 never 로 쓸 수 없다. 안내에 나오지 않는다.
    f.config(&["a/"], &[]);
    let stderr = never(&["--arm", "ws"]);
    assert!(
        stderr.contains("ws 색인을 쓸 수 없다: 설정이 바뀌었다"),
        "{stderr}"
    );
    for extra in [&[][..], &["--arm", "m-mixed"]] {
        let stderr = never(extra);
        assert!(stderr.contains("색인이 없다"), "{stderr}");
        assert!(
            !stderr.contains("`--arm ws` 로 쓸"),
            "쓸 수 없는 색인: {stderr}"
        );
        assert!(!stderr.contains(HINT), "{stderr}");
    }

    // 다시 만들면 돌아온다.
    f.index("ws");
    let stderr = never(&[]);
    assert!(stderr.contains(&format!("{HINT}. {LIST}")), "{stderr}");
}

#[test]
fn status_reports_each_arm() {
    let f = Fixture::new();
    basic(&f);
    f.index("ws");
    let out = f.ok(&["status", "--corpus", "t", "--json"]);
    let s: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(s["files"], 4);
    let arms = s["arms"].as_array().unwrap();
    assert_eq!(arms[0]["arm"], "ws");
    assert_eq!(arms[0]["index"], true);
    assert_eq!(arms[0]["fresh"], true);
    assert_eq!(arms[0]["docs"], 4);
    assert_eq!(arms[1]["arm"], "m");
    assert_eq!(arms[1]["index"], false);
    assert_eq!(arms[2]["arm"], "m-mixed");
    assert_eq!(arms[2]["index"], false);
    assert_eq!(arms.len(), 3);
    f.write("new.md", "새 노트\n");
    let s: Value =
        serde_json::from_slice(&f.ok(&["status", "--corpus", "t", "--json"]).stdout).unwrap();
    assert_eq!(s["arms"][0]["fresh"], false);
    assert_eq!(s["arms"][0]["stale"]["added"], 1);
    let human = String::from_utf8(f.ok(&["status", "--corpus", "t"]).stdout).unwrap();
    assert!(human.contains("ws: 낡음: 추가 1"), "{human}");
    assert!(human.contains("  m: 색인 없음"), "{human}");
    assert!(human.contains("  m-mixed: 색인 없음"), "{human}");
}

/// 색인 형식 판 1 캐시의 늦은 이관(W5 PR 1). 판 3 전 코드가 쓴 캐시를 흉내 낸다: 지금 코드로 색인한 뒤 색인 파일을
/// `Index::to_legacy_bytes`(판 3 → 판 1·2, `hapax-core` 의 `tests/format_v3.rs` 가 바뀌기 전 코드의 바이트와 같음을 본다)로
/// 바꾸고 manifest 의 `index_checksum` 을 맞춘다. CLI 는 layout single 만 쓰므로 옛 판은 판 1 이다.
/// - 열기는 다시 쓰지 않는다: `--refresh never` 와 바뀐 파일이 없는 `auto` 질의는 옛 판으로 답하고 파일이 그대로다.
///   답은 판 3 으로 답할 때와 (경로, 점수 비트)까지 같다. 파일이 바뀌어도 `never` 는 옛 판으로 답한다(낡았다고 알린다).
/// - 다음 병합 쓰기(파일이 바뀐 `auto` 질의)가 판 3 을 쓰고, 그 바이트는 `hapax index --full` 과 같다.
/// - `hapax index` 는 늘 다시 색인하는(병합) 명령이라 바뀐 파일이 없어도 판 3 을 쓴다.
/// - `hapax status` 가 판을 보인다.
#[test]
fn legacy_format_caches_migrate_on_the_next_merge() {
    let answer = |r: &Value| -> Vec<(String, u64)> {
        r["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                (
                    h["path"].as_str().unwrap().to_owned(),
                    h["score"].as_f64().unwrap().to_bits(),
                )
            })
            .collect()
    };
    let status_line =
        |f: &Fixture| String::from_utf8(f.ok(&["status", "--corpus", "t"]).stdout).unwrap();
    for arm in ["ws", "m-mixed"] {
        let f = Fixture::new();
        basic(&f);
        f.write("more.md", "rust 검색 엔진 노트 하나 더\n");
        f.index(arm);
        assert_eq!(index_version(&f, arm), index::FORMAT_VERSION);
        let expected = answer(&f.search("rust 검색", &["--arm", arm, "--refresh", "never"]));
        assert!(!expected.is_empty());

        let legacy = downgrade_cache(&f, arm);
        let status: Value =
            serde_json::from_slice(&f.ok(&["status", "--corpus", "t", "--json"]).stdout).unwrap();
        let row = status["arms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["arm"] == arm)
            .unwrap()
            .clone();
        assert_eq!(row["fresh"], true, "{arm}");
        assert_eq!(row["index_format"], index::FORMAT_VERSION_SINGLE, "{arm}");
        let human = status_line(&f);
        assert!(human.contains("형식 판 1"), "{human}");

        // 열기는 다시 쓰지 않는다: never, 바뀐 파일 없는 auto.
        for refresh in [&["--refresh", "never"][..], &[]] {
            let mut extra = vec!["--arm", arm];
            extra.extend_from_slice(refresh);
            let r = f.search("rust 검색", &extra);
            assert_eq!(r["refreshed"], false, "{arm} {refresh:?}");
            assert_eq!(
                answer(&r),
                expected,
                "{arm} {refresh:?}: 옛 판의 답 = 판 3 의 답"
            );
            assert!(
                f.index_bytes(arm) == legacy,
                "{arm} {refresh:?}: 쓰지 않는다"
            );
        }

        // 파일이 바뀌면 never 는 옛 판으로 답하고(낡았다고 알린다) 파일을 쓰지 않는다.
        f.write("more.md", "rust 검색 엔진 노트 하나 더, 고쳤다\n");
        let r = f.search("rust 검색", &["--arm", arm, "--refresh", "never"]);
        assert_eq!(r["index_stale"]["changed"], 1, "{arm}");
        assert!(f.index_bytes(arm) == legacy, "{arm}: never 는 쓰지 않는다");

        // 다음 병합 쓰기(파일이 바뀐 auto 질의)가 판 3 을 쓴다.
        let r = f.search("rust 검색", &["--arm", arm]);
        assert_eq!(r["refresh_kind"], "merge", "{arm}");
        assert_eq!(index_version(&f, arm), index::FORMAT_VERSION, "{arm}");
        Index::from_bytes(f.index_bytes(arm))
            .unwrap()
            .check_invariants()
            .unwrap();
        assert_same_as_full(&f, arm, "옛 판 바탕 auto 병합");
        let human = status_line(&f);
        assert!(
            human.contains(&format!("형식 판 {}", index::FORMAT_VERSION)),
            "{human}"
        );

        // hapax index 도 병합 쓰기다: 다시 옛 판으로 바꾸고, 파일을 고치지 않고 index.
        let legacy = downgrade_cache(&f, arm);
        let r = f.search("rust 검색", &["--arm", arm]);
        assert_eq!(r["refreshed"], false, "{arm}");
        assert!(f.index_bytes(arm) == legacy, "{arm}: 바뀐 것이 없는 auto");
        let out = f.ok(&["index", "--corpus", "t", "--arm", arm, "--json"]);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["refresh_kind"], "merge", "{arm}");
        assert_eq!(index_version(&f, arm), index::FORMAT_VERSION, "{arm}");
        assert_same_as_full(&f, arm, "옛 판 바탕 hapax index");
    }
}

/// 캐시의 판 3 색인을 같은 내용의 판 1 로 바꾸고 manifest 의 `index_checksum` 을 맞춘다. 판 1 바이트를 돌려준다.
fn downgrade_cache(f: &Fixture, arm: &str) -> Vec<u8> {
    let path = f.cache().join(format!("index-{arm}.idx"));
    let v3 = f.index_bytes(arm);
    let legacy = Index::from_bytes(v3.clone())
        .unwrap()
        .to_legacy_bytes()
        .unwrap();
    assert!(legacy.len() < v3.len());
    fs::write(&path, &legacy).unwrap();
    let header = index::read_header(&path).unwrap();
    assert_eq!(header.version, index::FORMAT_VERSION_SINGLE);
    let mut manifest = f.manifest(arm);
    manifest["index_checksum"] = hex(&header.checksum).into();
    fs::write(
        f.cache().join(format!("manifest-{arm}.json")),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    assert!(f.pair_matches(arm));
    legacy
}

fn index_version(f: &Fixture, arm: &str) -> u32 {
    index::read_header(&f.cache().join(format!("index-{arm}.idx")))
        .unwrap()
        .version
}

/// manifest 에서 만든 시각을 뺀 것. 병합과 전체 재색인의 manifest 를 견줄 때 쓴다.
fn manifest_without_time(f: &Fixture, arm: &str) -> Value {
    let mut manifest = f.manifest(arm);
    manifest
        .as_object_mut()
        .unwrap()
        .remove("created_at")
        .unwrap();
    manifest
}

/// 병합한 색인·manifest 가 `hapax index --full` 로 다시 만든 것과 같다(manifest 는 만든 시각만 다르다).
fn assert_same_as_full(f: &Fixture, arm: &str, what: &str) {
    let merged = f.index_bytes(arm);
    let manifest = manifest_without_time(f, arm);
    let out = f.ok(&["index", "--corpus", "t", "--arm", arm, "--full", "--json"]);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["refresh_kind"], "full", "{what}");
    assert!(
        merged == f.index_bytes(arm),
        "{arm} {what}: 색인 바이트가 다르다"
    );
    assert_eq!(manifest, manifest_without_time(f, arm), "{arm} {what}");
    assert!(f.pair_matches(arm));
}

/// 파일 수정(새 낱말·사라지는 낱말)·추가·삭제·이름 바꾸기·내용 제외로 빠지기·다시 들어오기·touch 와 수정 섞기를
/// 차례로 하고, 매번 auto 가 병합하며 그 결과가 전체 재색인과 바이트로 같은지 본다(두 arm).
/// 이름 붙은 편집 하나(말뭉치 사본을 고친다).
type Step<'a> = (&'a str, Box<dyn Fn(&Fixture) + 'a>);

#[test]
fn edits_merge_to_the_same_bytes_as_a_full_rebuild() {
    let f = Fixture::new();
    basic(&f);
    f.config(&["skip/"], &["acmecorp"]);
    f.write("skip/x.md", "제외 폴더 rust\n");
    f.write("bad.md", [0xC0u8, 0xFF, b'\n']);
    f.write("z-last.md", "마지막 파일 rust 엔진\n");
    for arm in ARMS {
        let first = f.search("rust", &["--arm", arm]);
        assert_eq!(first["refresh_kind"], "full", "{arm}");
        assert_eq!(
            f.search("rust", &["--arm", arm])["refresh_kind"],
            Value::Null
        );
    }
    let later =
        |path: &Path| fs::metadata(path).unwrap().modified().unwrap() + Duration::from_secs(7);
    let steps: Vec<Step> = vec![
        (
            "수정",
            Box::new(|f: &Fixture| {
                f.write(
                    "rust.md",
                    "# Rust\n\nRust 엔진에 새낱말 zebra 를 더했다. BM25 는 뺐다.\n",
                )
            }),
        ),
        (
            "추가",
            Box::new(|f: &Fixture| f.write("a/new.md", "새 노트 zebra rust 형태소\n")),
        ),
        (
            "삭제",
            Box::new(|f: &Fixture| fs::remove_file(f.root.join("a/korean.md")).unwrap()),
        ),
        (
            "이름 바꾸기",
            Box::new(|f: &Fixture| {
                fs::rename(f.root.join("a/new.md"), f.root.join("b-renamed.md")).unwrap()
            }),
        ),
        (
            "내용 제외",
            Box::new(|f: &Fixture| f.write("z-last.md", "이제 acmecorp 문서다\n")),
        ),
        (
            "다시 포함",
            Box::new(|f: &Fixture| f.write("z-last.md", "다시 들어온 마지막 rust\n")),
        ),
        (
            "UTF-8 로 고침",
            Box::new(|f: &Fixture| f.write("bad.md", "이제 읽힌다 rust\n")),
        ),
        (
            "touch 와 수정",
            Box::new(move |f: &Fixture| {
                let path = f.root.join("a/b/deep.md");
                set_mtime(&path, later(&path));
                f.write("empty.md", "빈 파일에 글 rust\n");
            }),
        ),
        (
            "첫·마지막 파일 수정",
            Box::new(|f: &Fixture| {
                f.write("a/b/deep.md", "## 깊은 곳\n고친 tantivy rust\n");
                f.write("z-last.md", "마지막을 또 고쳤다\n");
            }),
        ),
        (
            "모두 삭제",
            Box::new(|f: &Fixture| {
                for name in [
                    "rust.md",
                    "a/b/deep.md",
                    "b-renamed.md",
                    "z-last.md",
                    "bad.md",
                    "empty.md",
                ] {
                    fs::remove_file(f.root.join(name)).unwrap();
                }
            }),
        ),
        (
            "빈 말뭉치에 추가",
            Box::new(|f: &Fixture| f.write("again.md", "다시 rust\n")),
        ),
    ];
    for (what, step) in &steps {
        step(&f);
        for arm in ARMS {
            let out = f.ok(&["search", "rust", "--corpus", "t", "--json", "--arm", arm]);
            let r: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(r["refresh_kind"], "merge", "{arm} {what}");
            assert_eq!(r["refreshed"], true, "{arm} {what}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("병합, 분석"), "{arm} {what}: {stderr}");
            assert_same_as_full(&f, arm, what);
        }
    }
}

/// `refresh_kind`: 처음 full, 최신이면 null, touch 면 touch, never 는 늘 null. `hapax index` 는 쓸 수 있으면
/// 병합하고 `--full` 이면 전체 재색인한다.
#[test]
fn refresh_kind_and_index_full() {
    let f = Fixture::new();
    basic(&f);
    assert_eq!(f.search("rust", &[])["refresh_kind"], "full");
    assert_eq!(f.search("rust", &[])["refresh_kind"], Value::Null);
    let path = f.root.join("rust.md");
    set_mtime(
        &path,
        fs::metadata(&path).unwrap().modified().unwrap() + Duration::from_secs(3),
    );
    assert_eq!(
        f.search("rust", &["--refresh", "never"])["refresh_kind"],
        Value::Null
    );
    let r = f.search("rust", &[]);
    assert_eq!(
        (r["refresh_kind"].clone(), r["refreshed"].clone()),
        ("touch".into(), false.into())
    );
    f.write("rust.md", "바뀐 rust\n");
    assert_eq!(
        f.search("rust", &["--refresh", "never"])["refresh_kind"],
        Value::Null
    );
    assert_eq!(f.search("rust", &[])["refresh_kind"], "merge");

    let index = |extra: &[&str]| -> Value {
        let mut args = vec!["index", "--corpus", "t", "--json"];
        args.extend_from_slice(extra);
        serde_json::from_slice(&f.ok(&args).stdout).unwrap()
    };
    let merged = index(&[]);
    assert_eq!(merged["refresh_kind"], "merge");
    assert_eq!(merged["analyzed"], 0, "바뀐 파일이 없으면 분석하지 않는다");
    assert_eq!(merged["fallback"], Value::Null);
    f.write("new.md", "새 파일\n");
    let merged = index(&[]);
    assert_eq!(
        (merged["refresh_kind"].clone(), merged["analyzed"].clone()),
        ("merge".into(), 1.into())
    );
    let full = index(&["--full"]);
    assert_eq!(
        (full["refresh_kind"].clone(), full["analyzed"].clone()),
        ("full".into(), 5.into())
    );
    assert_eq!(full["snapshot"].as_str().unwrap().len(), 16);
    // 사람용 출력도 어느 쪽인지 말한다.
    let out = f.ok(&["index", "--corpus", "t"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("병합(분석 0)"));
    let out = f.ok(&["index", "--corpus", "t", "--full"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("전체 ·"));
}

/// 옛 manifest(형식 판 1)는 쓸 수 없는 것으로 보고 한 번 전체 재색인한다.
#[test]
fn old_manifest_format_forces_a_full_rebuild() {
    let f = Fixture::new();
    basic(&f);
    f.index("ws");
    let path = f.cache().join("manifest-ws.json");
    let mut manifest = f.manifest("ws");
    manifest["format"] = 1.into();
    fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
    let out = f.run(&["search", "rust", "--corpus", "t", "--refresh", "never"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("형식 판 1"));
    // status 는 "색인 없음" 대신 쓸 수 없는 까닭을 보인다.
    let human = String::from_utf8(f.ok(&["status", "--corpus", "t"]).stdout).unwrap();
    assert!(
        human.contains("ws: 쓸 수 없음: manifest 를 쓸 수 없다"),
        "{human}"
    );
    assert!(human.contains("형식 판 1"), "{human}");
    assert!(human.contains("m: 색인 없음"), "{human}");
    let r = f.search("rust", &[]);
    assert_eq!(r["refresh_kind"], "full");
    assert_eq!(f.manifest("ws")["format"], 2);
    f.write("rust.md", "바뀐 rust\n");
    assert_eq!(f.search("rust", &[])["refresh_kind"], "merge");
    // 색인 파일만 남고 manifest 가 없어도 "색인 없음"이 아니라 그 까닭을 보인다.
    fs::remove_file(&path).unwrap();
    let human = String::from_utf8(f.ok(&["status", "--corpus", "t"]).stdout).unwrap();
    assert!(
        human.contains("ws: 쓸 수 없음: manifest 가 없다(색인 파일만 있다)"),
        "{human}"
    );
}

/// 이전 색인 본문이 깨졌으면(헤더 체크섬 칸은 manifest 와 짝이라 쓸 수 있어 보인다) 병합이 실패하고 같은 잠금 아래서
/// 전체 재색인으로 넘어간다. 결과는 전체 재색인과 같다.
#[test]
fn broken_base_falls_back_to_a_full_rebuild() {
    let f = Fixture::new();
    basic(&f);
    f.index("ws");
    let mut bytes = f.index_bytes("ws");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(f.cache().join("index-ws.idx"), bytes).unwrap();
    f.write("rust.md", "바뀐 rust\n");
    let out = f.ok(&["search", "rust", "--corpus", "t", "--json"]);
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r["refresh_kind"], "full");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("병합하지 못해 전체 재색인한다"), "{stderr}");
    assert!(stderr.contains("체크섬"), "{stderr}");
    assert_same_as_full(&f, "ws", "깨진 이전 색인");

    // `hapax index` 도 같은 길로 넘어가고 그 이유를 결과에 싣는다.
    let mut bytes = f.index_bytes("ws");
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(f.cache().join("index-ws.idx"), bytes).unwrap();
    let out = f.ok(&["index", "--corpus", "t", "--json"]);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["refresh_kind"], "full");
    assert!(report["fallback"].as_str().unwrap().contains("체크섬"));
}

/// 리뷰 재현(E1·E2): 크기·mtime 에 드러나지 않는 변경 — 같은 길이로 고치고 mtime 을 되돌린 파일, 읽기 권한을 없앤
/// 파일 — 은 `auto` 병합이 읽지 않아 놓친다. 그 hit 는 stale 이고 stderr 가 `hapax index` 를 안내한다. `hapax index` 는
/// 모든 파일을 읽어 내용으로 견주므로 `--full` 과 같은 바이트·manifest 를 만든다(두 arm).
#[cfg(unix)]
#[test]
fn index_merges_by_content_even_when_stat_hides_the_change() {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new();
    basic(&f);
    f.config(&["a/b/"], &[]);
    f.write("same.md", "rust alpha\n");
    f.write("locked.md", "rust 잠긴 파일\n");
    for arm in ARMS {
        f.index(arm);
    }
    // E2: 같은 길이로 고치고 mtime 을 되돌린다.
    let same = f.root.join("same.md");
    let mtime = fs::metadata(&same).unwrap().modified().unwrap();
    f.write("same.md", "rust omega\n");
    set_mtime(&same, mtime);
    // E1: 바뀌지 않은 파일의 읽기 권한을 없앤다(mtime 은 그대로다). root 로 돌면 권한이 막지 않는다.
    let locked = f.root.join("locked.md");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let blocked = fs::read(&locked).is_err();
    // 다른 파일 하나를 고쳐 auto 가 병합하게 한다.
    f.write("rust.md", "# Rust\n\n고친 rust 파일\n");
    for arm in ARMS {
        let out = f.ok(&["search", "omega", "--corpus", "t", "--json", "--arm", arm]);
        let r: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(r["refresh_kind"], "merge", "{arm}");
        assert!(
            paths(&r).is_empty(),
            "{arm}: auto 는 stat 이 같은 파일을 읽지 않는다"
        );
        let out = f.ok(&["search", "alpha", "--corpus", "t", "--json", "--arm", arm]);
        let r: Value = serde_json::from_slice(&out.stdout).unwrap();
        let hit = r["hits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["path"].as_str().unwrap().ends_with("/same.md"))
            .unwrap();
        assert_eq!(hit["stale"], true, "{arm}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            stderr
                .lines()
                .filter(|l| l.contains(&format!("`hapax index --corpus t --arm {arm}`")))
                .count(),
            1,
            "{arm}: 응답당 한 줄 — {stderr}"
        );

        let out = f.ok(&["index", "--corpus", "t", "--arm", arm, "--json"]);
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(report["refresh_kind"], "merge", "{arm}");
        assert_eq!(
            report["analyzed"], 1,
            "{arm}: 내용이 바뀐 same.md 만 분석한다"
        );
        assert_eq!(
            report["read_files"].as_u64().unwrap() + 1,
            report["files"].as_u64().unwrap(),
            "{arm}: 제외 폴더(a/b/deep.md) 밖의 모든 후보를 읽는다"
        );
        assert_eq!(
            report["counts"]["skipped_unreadable"],
            usize::from(blocked),
            "{arm}"
        );
        assert_same_as_full(&f, arm, "stat 에 드러나지 않는 변경");
        let out = f.ok(&["search", "omega", "--corpus", "t", "--json", "--arm", arm]);
        let r: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(paths(&r).len(), 1, "{arm}");
        assert_eq!(r["hits"][0]["stale"], false, "{arm}");
        assert!(out.stderr.is_empty(), "{arm}");
    }
    // 바뀐 것이 없어도 `hapax index` 는 모두 읽고, 분석은 하지 않는다.
    let out = f.ok(&["index", "--corpus", "t", "--json"]);
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        (report["refresh_kind"].clone(), report["analyzed"].clone()),
        ("merge".into(), 0.into())
    );
    assert_same_as_full(&f, "ws", "바뀐 것 없음");
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
}
