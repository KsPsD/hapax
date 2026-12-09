//! LLM 판정(비공개 평가용).
//!
//! 판정 묶음(`pool` 이 만든 `<qid>.md`)마다 새 맥락의 `claude -p` 를 한 번 부르고, 답을 풀과 대조해
//! qrels 로 쓴다.
//!
//! - 판정자는 도구·MCP 없이 묶음만 본다(`--tools ""`, `--strict-mcp-config`). 작업 폴더는 빈 임시 폴더다.
//! - 판정 기준은 이 크레이트에 고정한 [`RUBRIC`] 이다. 그 지문(FNV-1a 64)을 요약에 적는다.
//! - 답의 문서 집합이 풀과 다르거나 호출이 실패하면 다시 부른다. 정해진 횟수 안에 안 맞으면 오류로 멈춘다.
//! - 이미 qrels 가 있는 질의는 건너뛴다. 그래서 끊긴 판정을 같은 명령으로 이어 갈 수 있다.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use hapax_eval::stats::{FNV_OFFSET, fnv1a64};
use serde::Serialize;

/// 판정 기준. 묶음 앞에 붙여 판정자에게 준다.
pub const RUBRIC: &str = include_str!("judge_rubric.md");

pub fn rubric_fingerprint() -> String {
    format!("{:016x}", fnv1a64(FNV_OFFSET, RUBRIC.as_bytes()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgment {
    pub docid: String,
    pub grade: u8,
    pub reason: String,
}

/// 판정자 답에서 `qid\tdocid\t등급[\t근거]` 줄만 읽는다. 다른 줄(머리말, 코드 울타리)은 버린다.
/// 등급은 0·1·2 만 받는다.
pub fn parse_answer(qid: &str, text: &str) -> Vec<Judgment> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim().trim_matches('`');
        let mut cells = line.splitn(4, '\t');
        let (Some(q), Some(docid), Some(grade)) = (cells.next(), cells.next(), cells.next()) else {
            continue;
        };
        let grade = match grade.trim() {
            "0" => 0,
            "1" => 1,
            "2" => 2,
            _ => continue,
        };
        if q.trim() != qid || docid.trim().is_empty() {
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
#[derive(Debug, Default, Clone, Serialize)]
pub struct Call {
    pub result: String,
    pub is_error: bool,
    pub model: String,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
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
        cost_usd: value["total_cost_usd"].as_f64().unwrap_or(0.0),
        duration_ms: number(&value["duration_ms"]),
    })
}

/// 새 맥락의 `claude -p` 를 빈 작업 폴더에서 한 번 부른다. (원래 JSON, 벽시계 초)를 돌려준다.
fn call_claude(claude: &str, model: &str, prompt: &str, workdir: &Path) -> Result<(String, f64)> {
    use std::io::Write as _;
    let started = Instant::now();
    let mut child = Command::new(claude)
        .args([
            "-p",
            "--model",
            model,
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--output-format",
            "json",
        ])
        .current_dir(workdir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("{claude} 를 실행하지 못했다"))?;
    // 쓰기를 따로 돌린다. 자식이 stdin 을 다 읽기 전에 stdout·stderr 를 채우면 한 스레드로는 서로 기다린다.
    let mut stdin = child.stdin.take().context("stdin 을 열지 못했다")?;
    let input = prompt.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let output = child.wait_with_output()?;
    let written = writer.join();
    // 자식이 일찍 끝나면 쓰기는 BrokenPipe 로 실패한다. 그때는 자식의 종료 상태와 stderr 가 더 쓸모 있다.
    ensure!(
        output.status.success(),
        "claude 가 {} 로 끝났다: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    match written {
        Ok(result) => result.context("claude 에 묶음을 다 쓰지 못했다")?,
        Err(_) => bail!("stdin 쓰기 스레드가 멈췄다"),
    }
    Ok((
        String::from_utf8(output.stdout).context("claude 출력이 UTF-8 이 아니다")?,
        started.elapsed().as_secs_f64(),
    ))
}

/// 질의 하나의 판정 결과(요약용).
#[derive(Debug, Serialize)]
pub struct QueryLog {
    pub qid: String,
    pub pairs: usize,
    pub attempts: usize,
    pub wall_secs: f64,
    pub call: Call,
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub model: String,
    pub rubric: String,
    pub judged_now: usize,
    pub skipped: usize,
    pub pairs: usize,
    pub queries: Vec<QueryLog>,
}

pub struct Options<'a> {
    pub packets: &'a Path,
    pub out: &'a Path,
    pub model: &'a str,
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

fn temp_workdir() -> Result<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("hapax-judge-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// 묶음을 판정해 `out/<qid>.qrels`·`<qid>.reasons.tsv`·`<qid>.json`, 끝에 `all.qrels`·`summary.json` 을 쓴다.
pub fn run(options: &Options<'_>) -> Result<Summary> {
    ensure!(options.attempts >= 1, "attempts 는 1 이상이어야 한다");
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
    let workdir = temp_workdir()?;
    let mut summary = Summary {
        model: options.model.to_owned(),
        rubric: rubric_fingerprint(),
        judged_now: 0,
        skipped: 0,
        pairs: 0,
        queries: Vec::new(),
    };
    let result = (|| -> Result<()> {
        for (qid, docs) in &chosen {
            let qrels_path = options.out.join(format!("{qid}.qrels"));
            if qrels_path.exists() {
                summary.skipped += 1;
                continue;
            }
            let packet_path = options.packets.join(format!("{qid}.md"));
            let packet = fs::read_to_string(&packet_path)
                .with_context(|| format!("{} 를 읽지 못했다", packet_path.display()))?;
            let prompt = format!("{RUBRIC}{packet}");
            let mut last_problem = String::new();
            let mut done = None;
            for attempt in 1..=options.attempts {
                let (raw, wall) =
                    match call_claude(options.claude, options.model, &prompt, &workdir) {
                        Ok(ok) => ok,
                        Err(error) => {
                            last_problem = format!("{error:#}");
                            continue;
                        }
                    };
                let call = match parse_cli_json(&raw) {
                    Ok(call) if !call.is_error => call,
                    Ok(_) => {
                        last_problem = "claude 가 오류 결과를 냈다".to_owned();
                        continue;
                    }
                    Err(error) => {
                        last_problem = format!("{error:#}");
                        continue;
                    }
                };
                match match_pool(docs, &parse_answer(qid, &call.result)) {
                    Ok(judgments) => {
                        done = Some((raw, wall, call, judgments, attempt));
                        break;
                    }
                    Err(problem) => last_problem = problem,
                }
            }
            let Some((raw, wall, call, judgments, attempts)) = done else {
                bail!(
                    "{qid}: {}번 불러도 판정을 얻지 못했다 — {last_problem}",
                    options.attempts
                );
            };
            fs::write(options.out.join(format!("{qid}.json")), &raw)?;
            let reasons: String = judgments
                .iter()
                .map(|j| format!("{}\t{}\t{}\n", j.docid, j.grade, j.reason))
                .collect();
            fs::write(options.out.join(format!("{qid}.reasons.tsv")), reasons)?;
            let qrels: String = judgments
                .iter()
                .map(|j| format!("{qid} 0 {} {}\n", j.docid, j.grade))
                .collect();
            fs::write(&qrels_path, qrels)?;
            summary.judged_now += 1;
            summary.queries.push(QueryLog {
                qid: qid.clone(),
                pairs: judgments.len(),
                attempts,
                wall_secs: wall,
                call: Call {
                    result: String::new(),
                    ..call
                },
            });
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&workdir);
    result?;
    let mut all = String::new();
    for (qid, _) in &pool {
        let path = options.out.join(format!("{qid}.qrels"));
        if path.exists() {
            let text = fs::read_to_string(&path)?;
            summary.pairs += text.lines().count();
            all.push_str(&text);
        }
    }
    fs::write(options.out.join("all.qrels"), all)?;
    fs::write(
        options.out.join("summary.json"),
        serde_json::to_string_pretty(&summary)?,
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
        let text = "다음은 판정이다.\n```\nq1\ta\t2\t핵심\nq1\tb\t0\nq2\tc\t1\t다른 질의\nq1\td\t3\t등급 밖\n```\n";
        let got = parse_answer("q1", text);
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
            ]
        );
    }

    #[test]
    fn answer_must_cover_the_pool_exactly() {
        let pool = docs(&["a", "b", "c"]);
        let answer = parse_answer("q", "q\tc\t0\tx\nq\ta\t2\ty\nq\tb\t1\tz\n");
        let sorted = match_pool(&pool, &answer).unwrap();
        assert_eq!(
            sorted.iter().map(|j| j.docid.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        let short = parse_answer("q", "q\ta\t2\nq\tb\t1\n");
        assert!(match_pool(&pool, &short).unwrap_err().contains("빠짐 1"));
        let outside = parse_answer("q", "q\ta\t2\nq\tb\t1\nq\tc\t0\nq\tz\t0\n");
        assert!(match_pool(&pool, &outside).unwrap_err().contains("풀 밖 1"));
        let conflict = parse_answer("q", "q\ta\t2\nq\ta\t0\nq\tb\t1\nq\tc\t0\n");
        assert!(match_pool(&pool, &conflict).is_err());
        let repeated = parse_answer("q", "q\ta\t2\nq\ta\t2\nq\tb\t1\nq\tc\t0\n");
        assert_eq!(match_pool(&pool, &repeated).unwrap().len(), 3);
    }

    #[test]
    fn cli_json_fields_are_extracted() {
        let text = r#"{"type":"result","is_error":false,"result":"q\ta\t1\tx",
            "duration_ms":1200,"total_cost_usd":0.25,
            "usage":{"input_tokens":3,"cache_read_input_tokens":10,"cache_creation_input_tokens":500,"output_tokens":40},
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
    fn rubric_states_the_output_contract() {
        assert!(RUBRIC.contains("0 관련 없음") || RUBRIC.contains("**0 관련 없음**"));
        assert!(RUBRIC.contains("<qid>\t<docid>\t<등급>"));
        assert_eq!(rubric_fingerprint().len(), 16);
    }
}
