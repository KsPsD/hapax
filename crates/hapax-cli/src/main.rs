//! `hapax` — 에이전트가 셸에서 부르는 검색 CLI 와 MCP 서버.
//!
//! ```sh
//! hapax search <질의> --corpus <이름> [--json] [-k 20] [--arm ws|m|m-mixed] [--k1 0.9 --b 0.4] [--refresh auto|never] [--explain]
//! hapax index  --corpus <이름> [--arm ws|m|m-mixed] [--full] [--json]
//! hapax status --corpus <이름> [--json]
//! hapax mcp    --corpus <이름> [--arm ws|m|m-mixed] [--k1 0.9 --b 0.4] [--refresh auto|never] [--max-k 10]
//! ```
//!
//! `--arm` 기본값은 m-mixed 다([`CliArm::DEFAULT`]).

use std::io::Write;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::parser::ValueSource;
use clap::{ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use hapax_cli::arm::CliArm;
use hapax_cli::manifest::scan;
use hapax_cli::mcp;
use hapax_cli::paths::Corpus;
use hapax_cli::query::{DEFAULT_K, MAX_K};
use hapax_cli::run as request;
use hapax_cli::store::{self, ArmOrigin, Refresh};
use hapax_cli::timing::Timings;
use hapax_core::analysis::{Analyzer, hex};
use hapax_core::search::Bm25;

#[derive(Parser)]
#[command(
    name = "hapax",
    version,
    about = "평문 노트 말뭉치 검색: 질의마다 신선도를 확인하고, hit 에 경로·줄 범위·헤딩 경로·snippet 을 낸다"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// 어디를 어떻게 찾는가. `search` 와 `mcp` 가 같은 선택지를 받는다.
#[derive(Args)]
struct Retrieval {
    /// 말뭉치 이름(`<설정 폴더>/corpora/<이름>.json`)
    #[arg(long)]
    corpus: String,
    /// 분석: ws 어절, m 형태소, m-mixed 형태소 + 복합어·활용형 원형
    #[arg(long, value_enum, default_value_t = CliArm::DEFAULT)]
    arm: CliArm,
    #[arg(long, default_value_t = 0.9)]
    k1: f64,
    #[arg(long, default_value_t = 0.4)]
    b: f64,
    #[arg(long, value_enum, default_value_t = Refresh::Auto)]
    refresh: Refresh,
}

#[derive(Subcommand)]
enum Command {
    /// 검색한다. 색인이 낡았으면 기본(`--refresh auto`)으로 다시 만든 뒤 검색한다.
    Search {
        /// 질의(여러 낱말이면 공백으로 잇는다)
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
        #[command(flatten)]
        retrieval: Retrieval,
        /// 한 줄 JSON 으로 낸다(64 KiB 이하)
        #[arg(long)]
        json: bool,
        /// hit 수(1–50)
        #[arg(short = 'k', long = "k", default_value_t = DEFAULT_K as u32,
              value_parser = clap::value_parser!(u32).range(1..=MAX_K as i64))]
        k: u32,
        /// hit 마다 질의 단어별 점수(df·idf·tf·몫)를 낸다
        #[arg(long)]
        explain: bool,
        /// 재색인 분석 스레드 수(기본: 코어 수, 8 까지)
        #[arg(long, default_value_t = store::default_threads(),
              value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..=256))]
        threads: usize,
        /// 단계별 시간을 stderr 에 한 줄 JSON 으로 낸다(측정용)
        #[arg(long, hide = true)]
        timings: bool,
    },
    /// 무조건 색인 파일을 다시 쓴다. 이전 색인을 쓸 수 있으면 모든 파일을 읽어 내용(sha256)이 바뀐 문서만 분석해
    /// 병합한다(바이트는 전체 재색인과 같다).
    Index {
        #[arg(long)]
        corpus: String,
        /// 분석: ws 어절, m 형태소, m-mixed 형태소 + 복합어·활용형 원형
        #[arg(long, value_enum, default_value_t = CliArm::DEFAULT)]
        arm: CliArm,
        /// 병합하지 않고 모든 문서를 다시 분석한다
        #[arg(long)]
        full: bool,
        /// 분석 스레드 수(기본: 코어 수, 8 까지)
        #[arg(long, default_value_t = store::default_threads(),
              value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..=256))]
        threads: usize,
        /// 결과를 한 줄 JSON 으로 낸다
        #[arg(long)]
        json: bool,
    },
    /// 색인 유무·문서 수·낡은 정도·색인 시각을 arm 마다 본다(다시 만들지 않는다).
    Status {
        #[arg(long)]
        corpus: String,
        #[arg(long)]
        json: bool,
    },
    /// 검색 도구 하나(`search`)를 내는 stdio MCP 서버. stdin 이 끝나면 끝난다.
    Mcp {
        #[command(flatten)]
        retrieval: Retrieval,
        /// 도구가 내는 hit 수 상한(1–50). 도구 `k` 의 범위·기본값을 이것에 맞추고, 이보다 큰 `k`(50 까지)는 오류 없이
        /// 이것으로 자른다. 50 이면 상한이 없는 것과 같다(상한 옵션이 생기기 전의 서버)
        #[arg(long, default_value_t = mcp::DEFAULT_MAX_K as u32,
              value_parser = clap::value_parser!(u32).range(1..=MAX_K as i64))]
        max_k: u32,
    },
}

fn analyzer(arm: CliArm) -> Result<(Analyzer, String)> {
    let analyzer = Analyzer::new(arm.arm())?;
    let fingerprint = hex(&analyzer.fingerprint()?);
    Ok((analyzer, fingerprint))
}

/// 하위 명령(`search`·`mcp`)에서 `--arm` 을 주지 않아 기본값을 썼는가. `--arm` 이 있는 하위 명령에서만 부른다.
fn arm_defaulted(matches: &ArgMatches) -> bool {
    matches
        .subcommand()
        .is_some_and(|(_, sub)| sub.value_source("arm") == Some(ValueSource::DefaultValue))
}

fn run() -> Result<()> {
    let mut timings = Timings::new();
    // `Cli::parse()` 와 같다. `--arm` 을 직접 줬는지 보려고 matches 를 남긴다.
    let matches = Cli::command().get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    match cli.command {
        Command::Search {
            query,
            retrieval,
            json,
            k,
            explain,
            threads,
            timings: print_timings,
        } => {
            let query = query.join(" ");
            let params = Bm25::new(retrieval.k1, retrieval.b)?;
            let corpus = Corpus::load(&retrieval.corpus)?;
            timings.mark("config");
            let (analyzer, fingerprint) = analyzer(retrieval.arm)?;
            timings.mark("analyzer");
            let options = request::Options {
                k: k as usize,
                params,
                refresh: retrieval.refresh,
                origin: ArmOrigin {
                    defaulted: arm_defaulted(&matches),
                    server: false,
                },
                threads,
                explain,
            };
            let request::Outcome { response, report } = request::search(
                &corpus,
                &analyzer,
                &fingerprint,
                &query,
                options,
                &mut timings,
            )?;
            let text = if json {
                response.to_json_line()?
            } else {
                response.to_human()
            };
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(text.as_bytes())?;
            stdout.flush()?;
            timings.mark("output");
            if print_timings {
                // 재색인했으면 그 단계(걷기·읽기·열기·분석·병합·쓰기)도 싣는다.
                let mut value = serde_json::to_value(timings.report())?;
                value["refresh"] = serde_json::to_value(&report)?;
                eprintln!("hapax-timings {value}");
            }
        }
        Command::Index {
            corpus,
            arm,
            full,
            threads,
            json,
        } => {
            let corpus = Corpus::load(&corpus)?;
            let (analyzer, fingerprint) = analyzer(arm)?;
            let report = store::index(&corpus, &analyzer, &fingerprint, threads, full)?;
            if json {
                println!("{}", serde_json::to_string(&report)?);
            } else {
                let how = match report.refresh_kind {
                    store::RefreshKind::Merge => format!(
                        "병합(분석 {}) · {:.0} ms (걷기 {:.0} · 읽기 {:.0} · 열기 {:.0} · 분석 {:.0} · 병합 {:.0} · 쓰기 {:.0})",
                        report.analyzed,
                        report.total_ms,
                        report.walk_ms,
                        report.read_ms,
                        report.open_ms,
                        report.analyze_ms,
                        report.merge_ms,
                        report.write_ms
                    ),
                    _ => format!(
                        "전체 · {:.0} ms (걷기 {:.0} · 읽기 {:.0} · 분석 {:.0} · 쓰기 {:.0})",
                        report.total_ms,
                        report.walk_ms,
                        report.read_ms,
                        report.analyze_ms,
                        report.write_ms
                    ),
                };
                println!(
                    "{} {}: 문서 {} (후보 {}) · 색인 {} B · {how} · snapshot {}",
                    report.corpus,
                    report.arm,
                    report.docs,
                    report.files,
                    report.index_bytes,
                    report.snapshot
                );
            }
        }
        Command::Status { corpus, json } => {
            let corpus = Corpus::load(&corpus)?;
            let current = scan(corpus.root())?;
            let mut arms = Vec::new();
            for arm in CliArm::ALL {
                let (_, fingerprint) = analyzer(arm)?;
                arms.push(store::status(&corpus, arm.arm(), &fingerprint, &current)?);
            }
            if json {
                println!(
                    "{}",
                    serde_json::json!({"corpus": corpus.name, "files": current.files.len(), "arms": arms})
                );
            } else {
                println!("{}: 지금 .md 후보 {}", corpus.name, current.files.len());
                for s in &arms {
                    // 색인 파일이나 manifest 가 있는데 쓸 수 없으면(형식 판이 다르다 등) "색인 없음" 대신 그 까닭을 보인다.
                    let present = s.index_bytes.is_some() || s.snapshot.is_some();
                    let state = if let Some(problem) = s.problem.as_ref().filter(|_| present) {
                        format!("쓸 수 없음: {problem}")
                    } else if !s.index {
                        "색인 없음".to_owned()
                    } else if s.fresh {
                        "최신".to_owned()
                    } else {
                        let st = s.stale.context("최신이 아니면 낡은 정도가 있다")?;
                        let mut parts = vec![format!(
                            "낡음: 추가 {} · 변경 {} · 삭제 {}",
                            st.added, st.changed, st.removed
                        )];
                        for (flag, name) in [
                            (st.config, "설정 바뀜"),
                            (st.skipped, "건너뛴 폴더·이름 바뀜"),
                            (st.analysis, "분석기 바뀜"),
                            (st.rules, "읽기 규칙 판 바뀜"),
                            (st.pair_broken, "짝 깨짐"),
                        ] {
                            if flag {
                                parts.push(name.to_owned());
                            }
                        }
                        parts.join(" · ")
                    };
                    let detail = match (s.docs, s.index_bytes, &s.created_at) {
                        (Some(docs), Some(bytes), Some(at)) if s.index => {
                            let format = s
                                .index_format
                                .map_or_else(String::new, |v| format!(" · 형식 판 {v}"));
                            format!(" — 문서 {docs} · 색인 {bytes} B{format} · {at}")
                        }
                        _ => String::new(),
                    };
                    println!("  {}: {state}{detail}", s.arm);
                }
            }
        }
        Command::Mcp { retrieval, max_k } => {
            let params = Bm25::new(retrieval.k1, retrieval.b)?;
            // 없는 말뭉치는 첫 호출이 아니라 띄울 때 알린다. 설정은 호출마다 다시 읽는다.
            Corpus::load(&retrieval.corpus)?;
            let (analyzer, analysis) = analyzer(retrieval.arm)?;
            let server = mcp::Server {
                corpus: retrieval.corpus,
                analyzer,
                analysis,
                params,
                refresh: retrieval.refresh,
                arm_defaulted: arm_defaulted(&matches),
                threads: store::default_threads(),
                max_k: max_k as usize,
            };
            server.serve(std::io::stdin().lock(), std::io::stdout().lock())?;
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hapax: 오류: {e:#}");
            ExitCode::FAILURE
        }
    }
}
