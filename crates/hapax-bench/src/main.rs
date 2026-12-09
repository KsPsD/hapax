//! hapax-bench — 공개 벤치마크를 받고, tantivy 기준선으로 TREC run 을 만든다.
//!
//! ```sh
//! hapax-bench fetch                                  # MIRACL-ko 받기·검증 (~226 MB)
//! hapax-bench index --arm m                          # 기준선 색인
//! hapax-bench search --arm m --split dev             # run → $CACHE/runs/miracl-ko-dev-m.run
//! hapax-eval eval --qrels $CACHE/miracl-ko/qrels/dev.tsv --run $CACHE/runs/miracl-ko-dev-m.run
//! ```
//!
//! 비공개 노트 말뭉치 평가(출력은 모두 비공개 — `data/private/` 아래나 저장소 밖에만 쓴다):
//!
//! ```sh
//! hapax-bench seeds --sessions <세션 기록 폴더> --root <말뭉치 경로 조각> --out seeds.jsonl
//! hapax-bench notes-snapshot --corpus corpus.json   # 노트 폴더를 사본 하나로 얼린다
//! hapax-bench notes-index --corpus corpus.json --arm m
//! hapax-bench notes-search --corpus corpus.json --arm m --topics topics.tsv --out m.run
//! hapax-bench pool --corpus corpus.json --topics topics.tsv --run ws.run --run m.run --out-dir packets
//! hapax-bench judge --packets packets --model opus --out judgments/opus   # 묶음마다 새 맥락의 claude -p
//! ```

mod baseline;
mod judge;
mod miracl;
mod notes;
mod pool;
mod seeds;

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use std::collections::HashMap;

use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use hapax_eval::trec::{Run, write_ranking};

use baseline::{Arm, Morph};
use miracl::Split;

#[derive(Parser)]
#[command(
    name = "hapax-bench",
    version,
    about = "MIRACL-ko 를 받아 검증하고 tantivy 기준선 run 을 만든다"
)]
struct Cli {
    /// 캐시 루트(기본: $HAPAX_CACHE → $XDG_CACHE_HOME/hapax → ~/.cache/hapax)
    #[arg(long, global = true)]
    cache: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 매니페스트(datasets/miracl-ko.tsv)대로 받고 크기·sha256 을 대조한다
    Fetch,
    /// 기준선 색인을 새로 만든다(쓰기는 한 스레드·세그먼트 하나라 빌드마다 같다)
    Index {
        #[arg(long, value_enum)]
        arm: Arm,
        /// 형태소 분석 스레드 수(M 팔)
        #[arg(long, default_value_t = 4)]
        threads: usize,
        /// M 팔에서 구두점·기호로 시작하는 토큰을 남긴다(기본은 Nori 처럼 버린다)
        #[arg(long)]
        keep_punct: bool,
    },
    /// 기준선으로 질의를 돌려 TREC run 을 쓴다
    Search {
        #[arg(long, value_enum)]
        arm: Arm,
        #[arg(long, value_enum)]
        split: Split,
        /// 질의당 결과 수(1 이상)
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// run 파일(기본: $CACHE/runs/miracl-ko-<split>-<arm>.run)
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long)]
        keep_punct: bool,
    },
    /// 글을 팔의 분석기로 돌려 색인 단어를 한 줄에 하나씩 보인다(디버깅용)
    Analyze {
        #[arg(long, value_enum)]
        arm: Arm,
        /// M 팔에서 구두점·기호로 시작하는 토큰을 남긴다
        #[arg(long)]
        keep_punct: bool,
        /// 분석할 글(여러 개면 줄마다 따로)
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// 분석기만 돌려 질의당 단어 수를 본다(색인 불필요)
    QueryStats {
        #[arg(long, value_enum)]
        split: Split,
    },
    /// 세션 기록(Claude Code jsonl)에서 말뭉치를 검색한 호출을 뽑는다 — 실제 정보 요구의 씨앗
    Seeds {
        /// 세션 기록 폴더(프로젝트 폴더들의 부모)
        #[arg(long)]
        sessions: PathBuf,
        /// 말뭉치를 가리키는 경로 조각(검색 명령·Read 경로에서 찾는다)
        #[arg(long)]
        root: String,
        /// 프로젝트 폴더 이름에 이 조각이 있는 것만 쓴다(여러 번, 생략하면 전부, `=이름` 은 정확히 일치)
        #[arg(long = "project")]
        projects: Vec<String>,
        /// 프로젝트 폴더 이름에 이 조각이 있으면 건너뛴다(여러 번 줄 수 있다)
        #[arg(long = "exclude-project")]
        exclude_projects: Vec<String>,
        /// 말뭉치 설정. 주면 그 제외 규칙(폴더·단어)으로 씨앗도 거른다
        #[arg(long)]
        corpus: Option<PathBuf>,
        /// 검색 뒤 몇 번의 도구 호출 안에서 연 파일을 모을지
        #[arg(long, default_value_t = 30)]
        lookahead: usize,
        /// JSONL 출력(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// 노트 말뭉치(설정 JSON)를 읽어 사본 하나로 얼린다 → $CACHE/notes/<이름>/snapshot.jsonl.
    /// 색인·검색·판정 풀은 이 사본만 읽는다
    NotesSnapshot {
        #[arg(long)]
        corpus: PathBuf,
    },
    /// 얼린 노트 사본을 기준선으로 색인한다 → $CACHE/notes/<이름>/index-<팔>/
    NotesIndex {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, value_enum)]
        arm: Arm,
        #[arg(long, default_value_t = 4)]
        threads: usize,
    },
    /// 노트 말뭉치 색인으로 질의 TSV(qid 탭 질의)를 돌려 TREC run 을 쓴다
    NotesSearch {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long, value_enum)]
        arm: Arm,
        #[arg(long)]
        topics: PathBuf,
        #[arg(long, default_value_t = 100)]
        k: usize,
        /// run 출력(비공개)
        #[arg(long)]
        out: PathBuf,
    },
    /// 판정 풀(run 들의 상위 depth 합집합 + 추가 문서, 질의마다 섞음)과 질의별 판정 묶음을 만든다
    Pool {
        #[arg(long)]
        corpus: PathBuf,
        #[arg(long)]
        topics: PathBuf,
        #[arg(long = "run", required = true)]
        runs: Vec<PathBuf>,
        #[arg(long, default_value_t = 10)]
        depth: usize,
        /// 더 넣을 문서 TSV(qid 탭 말뭉치 루트 기준 경로)
        #[arg(long)]
        extra: Option<PathBuf>,
        /// 판정자에게 보일 정보 요구 TSV(qid 탭 설명)
        #[arg(long)]
        needs: Option<PathBuf>,
        /// 문서 본문을 앞에서 몇 자까지 보일지
        #[arg(long, default_value_t = 6000)]
        max_chars: usize,
        #[arg(long, default_value_t = 20_261_208)]
        seed: u64,
        /// 출력 폴더(비공개): pool.tsv 와 질의별 <qid>.md
        #[arg(long)]
        out_dir: PathBuf,
    },
    /// 판정 묶음마다 새 맥락의 `claude -p`(도구·MCP 없음)로 0/1/2 판정을 받아 qrels 로 쓴다.
    /// 이미 판정한 질의는 건너뛰어 끊긴 판정을 이어 간다
    Judge {
        /// `pool` 의 출력 폴더(pool.tsv 와 <qid>.md)
        #[arg(long)]
        packets: PathBuf,
        /// claude 모델 이름(예: opus, fable, sonnet)
        #[arg(long)]
        model: String,
        /// 출력 폴더(비공개): <qid>.qrels·<qid>.reasons.tsv·<qid>.json·all.qrels·summary.json
        #[arg(long)]
        out: PathBuf,
        /// 이 질의만 판정한다(여러 번 줄 수 있다. 생략하면 전부)
        #[arg(long = "qid")]
        qids: Vec<String>,
        /// 호출 실패나 풀과 다른 답이 나오면 몇 번까지 부를지
        #[arg(long, default_value_t = 2)]
        attempts: usize,
        /// claude 실행 파일
        #[arg(long, default_value = "claude")]
        claude: String,
    },
}

/// 비공개 출력이 저장소 안 공개 경로에 떨어지는 것을 막는다(실수 방지용이지 보안 경계는 아니다).
/// 현재 폴더가 git 작업 트리 루트일 때, 그 안이면 `data/private/` 아래만 허용한다.
fn ensure_private(path: &Path) -> Result<()> {
    let cwd = std::env::current_dir()?;
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let inside_repo = cwd.join(".git").exists() && absolute.starts_with(&cwd);
    ensure!(
        !inside_repo || absolute.starts_with(cwd.join("data").join("private")),
        "{} 는 저장소 안 공개 경로다 — 비공개 출력은 data/private/ 아래나 저장소 밖에 둔다",
        path.display()
    );
    Ok(())
}

fn notes_dir(cache: &Path, config: &notes::CorpusConfig) -> PathBuf {
    cache.join("notes").join(&config.name)
}

fn variant(arm: Arm, keep_punct: bool) -> String {
    match (arm, keep_punct) {
        (Arm::M, true) => "m-keep-punct".to_owned(),
        _ => arm.name().to_owned(),
    }
}

fn morph_for(arm: Arm, keep_punct: bool) -> Result<Option<Morph>> {
    Ok(match arm {
        Arm::M => Some(Morph::new(!keep_punct)?),
        Arm::Ws => None,
    })
}

/// 지금 코드·매니페스트로 계산한 색인 조건.
fn condition(arm: Arm, keep_punct: bool, morph: Option<&Morph>) -> Result<baseline::Condition> {
    Ok(baseline::Condition {
        variant: variant(arm, keep_punct),
        analyzer: baseline::analyzer_fingerprint(arm, morph)?,
        corpus: miracl::corpus_fingerprint()?,
    })
}

/// 노트 사본 색인의 조건. 말뭉치 지문은 사본 파일의 sha256 이다.
fn notes_condition(arm: Arm, morph: Option<&Morph>, snapshot: &str) -> Result<baseline::Condition> {
    Ok(baseline::Condition {
        variant: variant(arm, false),
        analyzer: baseline::analyzer_fingerprint(arm, morph)?,
        corpus: format!("notes:{snapshot}"),
    })
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let cache = match cli.cache {
        Some(dir) => dir,
        None => miracl::cache_root()?,
    };
    let data = cache.join("miracl-ko");
    match cli.command {
        Command::Fetch => {
            miracl::fetch(&data)?;
            eprintln!("완료: {}", data.display());
        }
        Command::Index {
            arm,
            threads,
            keep_punct,
        } => {
            miracl::verify(&data)?;
            let start = Instant::now();
            let passages = miracl::read_corpus(&data)?;
            eprintln!(
                "말뭉치 {}개 적재 {:.1}s",
                passages.len(),
                start.elapsed().as_secs_f64()
            );
            let morph = morph_for(arm, keep_punct)?;
            let condition = condition(arm, keep_punct, morph.as_ref())?;
            let dir = data.join(format!("index-{}", condition.variant));
            let stats = baseline::build(&dir, arm, &passages, morph.as_ref(), threads, &condition)?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::Search {
            arm,
            split,
            k,
            out,
            keep_punct,
        } => {
            let name = variant(arm, keep_punct);
            let dir = data.join(format!("index-{name}"));
            let topics = miracl::read_topics(&data, split)?;
            let morph = morph_for(arm, keep_punct)?;
            let condition = condition(arm, keep_punct, morph.as_ref())?;
            let (results, stats) =
                baseline::search(&dir, arm, morph.as_ref(), &topics, k, &condition)?;
            let out = out.unwrap_or_else(|| {
                cache
                    .join("runs")
                    .join(format!("miracl-ko-{}-{name}.run", split.name()))
            });
            write_run(&out, &format!("tantivy-{name}"), &results)?;
            eprintln!(
                "run {} — 평가: hapax-eval eval --qrels {} --run {}",
                out.display(),
                miracl::qrels_path(&data, split).display(),
                out.display()
            );
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::Analyze {
            arm,
            keep_punct,
            text,
        } => {
            let morph = morph_for(arm, keep_punct)?;
            for line in &text {
                let terms = baseline::query_terms(arm, morph.as_ref(), line)?;
                println!("{line}\t{}", terms.join(" | "));
            }
        }
        Command::QueryStats { split } => {
            let topics = miracl::read_topics(&data, split)?;
            for (arm, keep_punct) in [(Arm::Ws, false), (Arm::M, false), (Arm::M, true)] {
                let morph = morph_for(arm, keep_punct)?;
                let mut total = 0usize;
                let mut empty = 0usize;
                for (_, query) in &topics {
                    let terms = baseline::query_terms(arm, morph.as_ref(), query)?;
                    total += terms.len();
                    empty += usize::from(terms.is_empty());
                }
                println!(
                    "{}\t질의 {}\t평균 단어 {:.2}\t빈 질의 {}",
                    variant(arm, keep_punct),
                    topics.len(),
                    total as f64 / topics.len().max(1) as f64,
                    empty
                );
            }
        }
        Command::Seeds {
            sessions,
            root,
            projects,
            exclude_projects,
            corpus,
            lookahead,
            out,
        } => {
            ensure_private(&out)?;
            let mut filter = seeds::Filter {
                projects,
                exclude_projects,
                ..Default::default()
            };
            if let Some(corpus) = corpus {
                let config = notes::CorpusConfig::from_path(&corpus)?;
                filter.drop_if_contains = config.exclude_if_contains;
                filter.exclude_dirs = config.exclude_dirs;
            }
            let seeds = seeds::extract(&sessions, &root, &filter, lookahead)?;
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = BufWriter::new(File::create(&out)?);
            for seed in &seeds {
                serde_json::to_writer(&mut file, seed)?;
                writeln!(file)?;
            }
            file.flush()?;
            let sessions_with_seeds = seeds
                .iter()
                .map(|s| (&s.project, &s.session))
                .collect::<std::collections::HashSet<_>>()
                .len();
            eprintln!(
                "씨앗 {}개(세션 {}개) → {}",
                seeds.len(),
                sessions_with_seeds,
                out.display()
            );
        }
        Command::NotesSnapshot { corpus } => {
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let notes = notes::read(&config)?;
            let fingerprint = notes::write_snapshot(&notes_dir(&cache, &config), &notes)?;
            println!(
                "{}",
                serde_json::json!({
                    "notes": notes.passages.len(),
                    "excluded_by_dir": notes.excluded_by_dir,
                    "excluded_by_content": notes.excluded_by_content,
                    "redacted_lines": notes.redacted_lines,
                    "snapshot": fingerprint,
                })
            );
        }
        Command::NotesIndex {
            corpus,
            arm,
            threads,
        } => {
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let base = notes_dir(&cache, &config);
            let snapshot = notes::read_snapshot(&base)?;
            let morph = morph_for(arm, false)?;
            let condition = notes_condition(arm, morph.as_ref(), &snapshot.fingerprint)?;
            let stats = baseline::build(
                &base.join(format!("index-{}", arm.name())),
                arm,
                &snapshot.passages,
                morph.as_ref(),
                threads,
                &condition,
            )?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::NotesSearch {
            corpus,
            arm,
            topics,
            k,
            out,
        } => {
            ensure_private(&out)?;
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let base = notes_dir(&cache, &config);
            let fingerprint = notes::fingerprint(&base.join(notes::SNAPSHOT_FILE))?;
            let topics = pool::read_pairs(&topics)?;
            let morph = morph_for(arm, false)?;
            let condition = notes_condition(arm, morph.as_ref(), &fingerprint)?;
            let (results, stats) = baseline::search(
                &base.join(format!("index-{}", arm.name())),
                arm,
                morph.as_ref(),
                &topics,
                k,
                &condition,
            )?;
            write_run(&out, &format!("tantivy-{}", arm.name()), &results)?;
            println!("{}", serde_json::to_string(&stats)?);
        }
        Command::Judge {
            packets,
            model,
            out,
            qids,
            attempts,
            claude,
        } => {
            ensure_private(&out)?;
            let summary = judge::run(&judge::Options {
                packets: &packets,
                out: &out,
                model: &model,
                claude: &claude,
                attempts,
                qids: &qids,
            })?;
            // f64 의 sum() 은 빈 목록에서 -0 이 된다(전부 건너뛴 경우).
            let wall = summary.queries.iter().fold(0.0, |sum, q| sum + q.wall_secs);
            let cost = summary
                .queries
                .iter()
                .fold(0.0, |sum, q| sum + q.call.cost_usd);
            println!(
                "{}",
                serde_json::json!({
                    "model": summary.model,
                    "rubric": summary.rubric,
                    "judged_now": summary.judged_now,
                    "skipped": summary.skipped,
                    "pairs": summary.pairs,
                    "wall_secs": wall,
                    "cost_usd": cost,
                })
            );
        }
        Command::Pool {
            corpus,
            topics,
            runs,
            depth,
            extra,
            needs,
            max_chars,
            seed,
            out_dir,
        } => {
            ensure_private(&out_dir)?;
            let config = notes::CorpusConfig::from_path(&corpus)?;
            let notes = notes::read_snapshot(&notes_dir(&cache, &config))?;
            let docs: HashMap<String, pool::Doc<'_>> = notes
                .paths
                .iter()
                .zip(&notes.passages)
                .map(|((docid, path), passage)| {
                    (
                        docid.clone(),
                        pool::Doc {
                            path,
                            text: &passage.text,
                        },
                    )
                })
                .collect();
            let topics = pool::read_pairs(&topics)?;
            let qids: Vec<String> = topics.iter().map(|(qid, _)| qid.clone()).collect();
            let runs = runs
                .iter()
                .map(|path| Run::from_path(path))
                .collect::<Result<Vec<_>>>()?;
            let mut extra_docs = Vec::new();
            let mut extra_missing = 0usize;
            if let Some(path) = extra {
                for (qid, relative) in pool::read_pairs(&path)? {
                    let docid = notes::docid(&relative);
                    if docs.contains_key(&docid) {
                        extra_docs.push((qid, docid));
                    } else {
                        extra_missing += 1;
                    }
                }
            }
            let needs: HashMap<String, String> = match needs {
                Some(path) => pool::read_pairs(&path)?.into_iter().collect(),
                None => HashMap::new(),
            };
            let (built, stats) = pool::build(&runs, &qids, depth, &extra_docs, seed);
            pool::write(&out_dir, &built, &topics, &needs, &docs, max_chars)?;
            println!(
                "{}",
                serde_json::json!({ "pool": stats, "extra_missing": extra_missing })
            );
        }
    }
    Ok(())
}

fn write_run(path: &Path, tag: &str, results: &[(String, baseline::Hits)]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = BufWriter::new(File::create(path)?);
    for (qid, hits) in results {
        write_ranking(
            &mut out,
            qid,
            hits.iter().map(|(docid, score)| (docid.as_str(), *score)),
            tag,
        )?;
    }
    out.flush()?;
    Ok(())
}
