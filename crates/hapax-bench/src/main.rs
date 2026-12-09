//! hapax-bench — 공개 벤치마크를 받고, tantivy 기준선으로 TREC run 을 만든다.
//!
//! ```sh
//! hapax-bench fetch                                  # MIRACL-ko 받기·검증 (~226 MB)
//! hapax-bench index --arm m                          # 기준선 색인
//! hapax-bench search --arm m --split dev             # run → $CACHE/runs/miracl-ko-dev-m.run
//! hapax-eval eval --qrels $CACHE/miracl-ko/qrels/dev.tsv --run $CACHE/runs/miracl-ko-dev-m.run
//! ```

mod baseline;
mod miracl;

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Result;
use clap::{Parser, Subcommand};
use hapax_eval::trec::write_ranking;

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
    /// 분석기만 돌려 질의당 단어 수를 본다(색인 불필요)
    QueryStats {
        #[arg(long, value_enum)]
        split: Split,
    },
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
