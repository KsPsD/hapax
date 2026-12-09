//! `hapax` — 에이전트가 셸에서 부르는 검색 CLI.
//!
//! ```sh
//! hapax search <질의> --corpus <이름> [--json] [-k 20] [--arm ws|m] [--k1 0.9 --b 0.4] [--refresh auto|never] [--explain]
//! hapax index  --corpus <이름> [--arm ws|m] [--full] [--json]
//! hapax status --corpus <이름> [--json]
//! ```

use std::io::Write;
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use hapax_cli::manifest::scan;
use hapax_cli::output::Response;
use hapax_cli::paths::Corpus;
use hapax_cli::query::{self, MAX_K};
use hapax_cli::store::{self, Refresh};
use hapax_cli::timing::Timings;
use hapax_core::analysis::{Analyzer, Arm, hex};
use hapax_core::corpus::Filter;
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

#[derive(Subcommand)]
enum Command {
    /// 검색한다. 색인이 낡았으면 기본(`--refresh auto`)으로 다시 만든 뒤 검색한다.
    Search {
        /// 질의(여러 낱말이면 공백으로 잇는다)
        #[arg(required = true, num_args = 1..)]
        query: Vec<String>,
        /// 말뭉치 이름(`<설정 폴더>/corpora/<이름>.json`)
        #[arg(long)]
        corpus: String,
        /// 한 줄 JSON 으로 낸다(64 KiB 이하)
        #[arg(long)]
        json: bool,
        /// hit 수(1–50)
        #[arg(short = 'k', long = "k", default_value_t = 20,
              value_parser = clap::value_parser!(u32).range(1..=MAX_K as i64))]
        k: u32,
        #[arg(long, value_enum, default_value_t = Arm::Ws)]
        arm: Arm,
        #[arg(long, default_value_t = 0.9)]
        k1: f64,
        #[arg(long, default_value_t = 0.4)]
        b: f64,
        #[arg(long, value_enum, default_value_t = Refresh::Auto)]
        refresh: Refresh,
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
        #[arg(long, value_enum, default_value_t = Arm::Ws)]
        arm: Arm,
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
}

fn analyzer(arm: Arm) -> Result<(Analyzer, String)> {
    let analyzer = Analyzer::new(arm)?;
    let fingerprint = hex(&analyzer.fingerprint()?);
    Ok((analyzer, fingerprint))
}

fn run() -> Result<()> {
    let mut timings = Timings::new();
    let cli = Cli::parse();
    match cli.command {
        Command::Search {
            query,
            corpus,
            json,
            k,
            arm,
            k1,
            b,
            refresh,
            explain,
            threads,
            timings: print_timings,
        } => {
            let query = query.join(" ");
            let params = Bm25::new(k1, b)?;
            let corpus = Corpus::load(&corpus)?;
            timings.mark("config");
            let (analyzer, fingerprint) = analyzer(arm)?;
            timings.mark("analyzer");
            // 잘못된 질의가 재색인을 일으키지 않게 신선도 확인보다 먼저 검사한다.
            query::terms(&analyzer, &query)?;
            let prepared = store::prepare(
                &corpus,
                &analyzer,
                &fingerprint,
                refresh,
                threads,
                &mut timings,
            )?;
            if let Some((before, report)) = &prepared.refreshed {
                let how = match report.refresh_kind {
                    store::RefreshKind::Merge => format!("병합, 분석 {}", report.analyzed),
                    _ => "전체".to_owned(),
                };
                eprintln!(
                    "hapax: {} {} 색인을 다시 만들었다({}) — {how} · 문서 {} · {:.0} ms",
                    corpus.name,
                    arm.name(),
                    before.describe(),
                    report.docs,
                    report.total_ms
                );
            }
            if let Some(n) = prepared.touched {
                eprintln!(
                    "hapax: {} {} — 파일 {n}개의 크기·mtime 만 바뀌고 내용은 그대로다. {}",
                    corpus.name,
                    arm.name(),
                    match refresh {
                        Refresh::Auto => "manifest 만 고쳤다(재색인 없음)",
                        Refresh::Never => {
                            "최신으로 본다. never 는 manifest 를 고치지 않아 이 파일들을 질의마다 다시 읽는다 — `--refresh auto` 질의나 `hapax index` 한 번이면 정리된다"
                        }
                    }
                );
            }
            let found = query::search(
                &prepared.index,
                &prepared.manifest.manifest,
                &Filter::new(&corpus.config),
                &analyzer,
                query::Request {
                    query: &query,
                    k: k as usize,
                    params,
                    explain,
                },
                &mut timings,
            )?;
            if found.stale_same_stat > 0 {
                eprintln!(
                    "hapax: hit {}개는 색인 뒤 내용이 바뀌었는데(stale) 크기·mtime 은 색인 때와 같다. 질의마다 하는 확인은 크기·mtime 만 보므로 auto 재색인으로는 고쳐지지 않는다 — `hapax index --corpus {} --arm {}` 가 모든 파일을 읽어 고친다",
                    found.stale_same_stat,
                    corpus.name,
                    arm.name()
                );
            }
            let response = Response {
                corpus: corpus.name.clone(),
                snapshot: prepared.manifest.snapshot().to_owned(),
                arm: arm.name(),
                k1,
                b,
                query,
                refreshed: prepared.refreshed.is_some(),
                refresh_kind: prepared.refresh_kind,
                index_stale: prepared.stale,
                took_ms: timings.elapsed_ms(),
                truncated: false,
                explain_dropped: false,
                filtered: found.filtered,
                hits: found.hits,
            };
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
                let mut report = serde_json::to_value(timings.report())?;
                report["refresh"] =
                    serde_json::to_value(prepared.refreshed.as_ref().map(|(_, r)| r))?;
                eprintln!("hapax-timings {report}");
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
            for arm in [Arm::Ws, Arm::M] {
                let (_, fingerprint) = analyzer(arm)?;
                arms.push(store::status(&corpus, arm, &fingerprint, &current)?);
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
                            format!(" — 문서 {docs} · 색인 {bytes} B · {at}")
                        }
                        _ => String::new(),
                    };
                    println!("  {}: {state}{detail}", s.arm);
                }
            }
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
