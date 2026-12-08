use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use hapax_eval::compare::{GUARD, PRIMARY};
use hapax_eval::{CompareConfig, Evaluation, Metric, Qrels, Report, Run, compare};
use serde_json::json;

#[derive(Parser)]
#[command(
    name = "hapax-eval",
    version,
    about = "TREC qrels·run 으로 검색 결과를 평가하고, 두 시스템을 질의 단위로 짝지어 비교한다"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// run 마다 지표 평균을 낸다
    Eval {
        /// TREC qrels (`qid iter docid grade`)
        #[arg(long)]
        qrels: PathBuf,
        /// TREC run (`qid Q0 docid rank score tag`). 여러 번 줄 수 있다. 이름은 파일 이름에서 확장자를 뗀 것
        #[arg(long = "run", required = true)]
        runs: Vec<PathBuf>,
        /// 지표(ndcg@10, recall@20, mrr@10, success@20, judged@10 …). 생략하면 기본 6개
        #[arg(short, long = "metric")]
        metrics: Vec<Metric>,
        /// 질의별 값을 TSV(run, qid, metric, value)로 쓸 파일
        #[arg(long)]
        per_query: Option<PathBuf>,
        /// 표 대신 JSON 으로 출력
        #[arg(long)]
        json: bool,
    },
    /// 기준 run 대비 쌍대 비교: Δ, bootstrap CI, 무작위화 p(Holm), σ_d, 검출 한계, 승격 판정
    Compare {
        #[arg(long)]
        qrels: PathBuf,
        /// 기준 run
        #[arg(long)]
        base: PathBuf,
        /// 비교할 run. 여러 번 줄 수 있다
        #[arg(long = "run", required = true)]
        runs: Vec<PathBuf>,
        /// 비교할 지표. 생략하면 nDCG@10·Recall@20(승격 규칙의 두 지표)
        #[arg(short, long = "metric")]
        metrics: Vec<Metric>,
        /// bootstrap 재표집 횟수
        #[arg(long, default_value_t = 10_000)]
        bootstrap: usize,
        /// 질의가 16개를 넘을 때 부호 뒤집기 표본 수
        #[arg(long, default_value_t = 10_000)]
        permutations: usize,
        #[arg(long, default_value_t = 20_261_208)]
        seed: u64,
        /// Recall@20 비열등 한계
        #[arg(long, default_value_t = 0.02)]
        margin: f64,
        #[arg(long)]
        json: bool,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Eval {
            qrels,
            runs,
            metrics,
            per_query,
            json,
        } => {
            let metrics = if metrics.is_empty() {
                Metric::DEFAULTS.to_vec()
            } else {
                metrics
            };
            let qrels = Qrels::from_path(&qrels)?;
            let evaluations = evaluate_all(&qrels, &runs, &metrics)?;
            if let Some(path) = per_query {
                write_per_query(&path, &evaluations)?;
            }
            let mut out = io::stdout().lock();
            if json {
                print_eval_json(&mut out, &evaluations)?;
            } else {
                print_eval_table(&mut out, &evaluations, &metrics)?;
            }
        }
        Command::Compare {
            qrels,
            base,
            runs,
            metrics,
            bootstrap,
            permutations,
            seed,
            margin,
            json,
        } => {
            let metrics = if metrics.is_empty() {
                vec![PRIMARY, GUARD]
            } else {
                metrics
            };
            let qrels = Qrels::from_path(&qrels)?;
            let (base_name, base_eval) = evaluate_all(&qrels, &[base], &metrics)?
                .pop()
                .expect("기준 run 하나");
            let evaluations = evaluate_all(&qrels, &runs, &metrics)?;
            let config = CompareConfig {
                bootstrap,
                permutations,
                seed,
                margin,
                ..CompareConfig::default()
            };
            let report = compare(&base_name, &base_eval, &evaluations, &metrics, &config)?;
            let mut out = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                print_compare_table(&mut out, &report)?;
            }
        }
    }
    Ok(())
}

fn run_name(path: &Path) -> String {
    path.file_stem().map_or_else(
        || path.display().to_string(),
        |s| s.to_string_lossy().into_owned(),
    )
}

fn evaluate_all(
    qrels: &Qrels,
    runs: &[PathBuf],
    metrics: &[Metric],
) -> Result<Vec<(String, Evaluation)>> {
    runs.iter()
        .map(|path| {
            let run = Run::from_path(path)?;
            let evaluation = Evaluation::new(qrels, &run, metrics);
            let name = run_name(path);
            for (count, what) in [
                (
                    evaluation.skipped_no_relevant.len(),
                    "정답 없는 질의를 뺐다",
                ),
                (
                    evaluation.missing_from_run.len(),
                    "run 에 없는 질의를 0점으로 셌다",
                ),
                (evaluation.run_only.len(), "qrels 에 없는 질의를 무시했다"),
            ] {
                if count > 0 {
                    eprintln!("[{name}] {count}개 — {what}");
                }
            }
            Ok((name, evaluation))
        })
        .collect()
}

fn write_per_query(path: &Path, evaluations: &[(String, Evaluation)]) -> Result<()> {
    let file =
        File::create(path).with_context(|| format!("{} 를 만들지 못했다", path.display()))?;
    let mut out = BufWriter::new(file);
    writeln!(out, "run\tqid\tmetric\tvalue")?;
    for (name, evaluation) in evaluations {
        for (metric, values) in evaluation.metrics.iter().zip(&evaluation.values) {
            for (qid, value) in evaluation.qids.iter().zip(values) {
                writeln!(out, "{name}\t{qid}\t{metric}\t{value}")?;
            }
        }
    }
    out.flush()?;
    Ok(())
}

fn fmt_value(x: f64) -> String {
    if x.is_finite() {
        format!("{x:.4}")
    } else {
        "—".to_owned()
    }
}

fn fmt_signed(x: f64) -> String {
    if x.is_finite() {
        format!("{x:+.4}")
    } else {
        "—".to_owned()
    }
}

fn print_eval_table(
    out: &mut impl Write,
    evaluations: &[(String, Evaluation)],
    metrics: &[Metric],
) -> Result<()> {
    let width = evaluations
        .iter()
        .map(|(name, _)| name.chars().count())
        .max()
        .unwrap_or(3)
        .max(3);
    write!(out, "{:<width$}  {:>5}", "run", "n")?;
    for metric in metrics {
        write!(out, "  {:>10}", metric.to_string())?;
    }
    writeln!(out)?;
    for (name, evaluation) in evaluations {
        write!(out, "{name:<width$}  {:>5}", evaluation.qids.len())?;
        for &metric in metrics {
            let mean = evaluation.mean(metric).unwrap_or(f64::NAN);
            write!(out, "  {:>10}", fmt_value(mean))?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn print_eval_json(out: &mut impl Write, evaluations: &[(String, Evaluation)]) -> Result<()> {
    let rows: Vec<_> = evaluations
        .iter()
        .map(|(name, evaluation)| {
            let means: serde_json::Map<String, serde_json::Value> = evaluation
                .metrics
                .iter()
                .map(|&m| (m.to_string(), json!(evaluation.mean(m))))
                .collect();
            json!({
                "run": name,
                "n": evaluation.qids.len(),
                "means": means,
                "skipped_no_relevant": evaluation.skipped_no_relevant.len(),
                "missing_from_run": evaluation.missing_from_run.len(),
                "run_only": evaluation.run_only.len(),
            })
        })
        .collect();
    serde_json::to_writer_pretty(&mut *out, &rows)?;
    writeln!(out)?;
    Ok(())
}

fn print_compare_table(out: &mut impl Write, report: &Report) -> Result<()> {
    let n = report.comparisons.first().map_or(0, |c| c.n);
    writeln!(
        out,
        "기준 {} · 질의 {n} · bootstrap {} · 시드 {}",
        report.base, report.config.bootstrap, report.config.seed
    )?;
    let width = report
        .comparisons
        .iter()
        .map(|c| c.run.chars().count())
        .max()
        .unwrap_or(3)
        .max(3);
    writeln!(
        out,
        "{:<width$}  {:<10}  {:>7}  {:>7}  {:>8}  {:>19}  {:>7}  {:>7}  {:>6}  {:>6}",
        "run", "metric", "base", "run", "delta", "95% CI", "p", "p_holm", "sd_d", "mde"
    )?;
    for c in &report.comparisons {
        let ci = format!("[{}, {}]", fmt_signed(c.ci_low), fmt_signed(c.ci_high));
        writeln!(
            out,
            "{:<width$}  {:<10}  {:>7}  {:>7}  {:>8}  {:>19}  {:>7}  {:>7}  {:>6}  {:>6}",
            c.run,
            c.metric.to_string(),
            fmt_value(c.base_mean),
            fmt_value(c.run_mean),
            fmt_signed(c.delta),
            ci,
            fmt_value(c.p),
            fmt_value(c.p_holm),
            fmt_value(c.sd_diff),
            fmt_value(c.mde),
        )?;
    }
    for verdict in &report.verdicts {
        let decision = if verdict.promote { "승격" } else { "보류" };
        writeln!(
            out,
            "판정 {}: {decision} — {}",
            verdict.run,
            verdict.reasons.join(", ")
        )?;
    }
    Ok(())
}
