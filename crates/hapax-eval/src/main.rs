use std::collections::HashSet;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use hapax_eval::compare::{GUARD, PRIMARY};
use hapax_eval::{
    Agreement, CompareConfig, Evaluation, Metric, Paired, Qrels, Report, Run, agreement, compare,
    judged, merge, paired, unjudged,
};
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
        /// TREC run (`qid Q0 docid rank score tag`). 여러 번 줄 수 있다. 이름은 파일 이름에서 확장자를 뗀 것이고 겹치면 안 된다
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
        /// 비교할 run. 여러 번 줄 수 있다. 이름(파일 이름에서 확장자를 뗀 것)이 기준·서로와 겹치면 안 된다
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
        /// Recall@20 비열등 한계, [0, 1)
        #[arg(long, default_value_t = 0.02)]
        margin: f64,
        #[arg(long)]
        json: bool,
    },
    /// 단위(과제·질의)마다 값 하나씩인 두 표(`단위<탭>값`)의 쌍대 비교: Δ(B − A), bootstrap CI, 부호 뒤집기 p,
    /// σ_d, 검출 한계. qrels·run 에서 나오지 않는 지표(에이전트 과제의 도달률·토큰 등)에 쓴다. `--json` 에는 꼬리
    /// 민감도(단위별 차이의 중앙값, 음·양·0 의 수, |차이| 상위 `--drop-top` 개를 뺀 평균)도 낸다
    Paired {
        #[arg(long)]
        a: PathBuf,
        #[arg(long)]
        b: PathBuf,
        /// 값 하나의 반올림 오차 상한(부호 뒤집기의 동점 판정 폭). 값을 그대로 적었으면 0
        #[arg(long, default_value_t = 0.0)]
        value_error: f64,
        /// 꼬리 민감도에서 뺄 |차이| 상위 단위 수(`--json` 의 `trimmed_mean`)
        #[arg(long, default_value_t = 5)]
        drop_top: usize,
        /// bootstrap 재표집 횟수
        #[arg(long, default_value_t = 10_000)]
        bootstrap: usize,
        /// 단위가 16개를 넘을 때 부호 뒤집기 표본 수
        #[arg(long, default_value_t = 10_000)]
        permutations: usize,
        #[arg(long, default_value_t = 20_261_208)]
        seed: u64,
        #[arg(long)]
        json: bool,
    },
    /// 두 판정 집합의 일치도(판정자 간·자기 일치): 일치율, 단순·선형·이차 가중 Cohen κ, 혼동표
    Agree {
        /// 판정 집합(qrels) 두 개. 둘 다 판정한 (qid, docid) 쌍만 센다
        #[arg(long = "qrels", required = true)]
        qrels: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// 두 판정에서 등급이 갈린 쌍을 `qid<TAB>docid` 로 쓴다(`hapax-bench pool --depth 0 --extra` 의 입력).
    /// 한쪽에만 있는 쌍이 있거나 쌍이 없으면 오류다
    Disagree {
        /// `hapax-bench judge` 출력 폴더 두 개(all.qrels·summary.json). 서로 다른 판정자(실제 모델)가 같은 묶음을
        /// 같은 조건(사본·기준·플래그·CLI 판·환경·발췌 규칙·질의별 묶음 지문)으로 판정했는지 견주고, 다르면 멈춘다.
        /// 같은 판정자의 재판정 일치도는 `agree` 로 잰다
        #[arg(long = "judged")]
        judged: Vec<PathBuf>,
        /// 판정 집합(qrels) 두 개. 판정 조건은 견주지 않는다(--judged 대신 쓸 때만)
        #[arg(long = "qrels", conflicts_with = "judged")]
        qrels: Vec<PathBuf>,
        /// 덜 판정한 질의(summary.json 의 pending)가 있는 판정 폴더도 받는다(없으면 멈춘다). 받아도 폴더별 수를
        /// 표준 출력에 쓴다. --judged 에만 쓴다
        #[arg(long)]
        allow_pending: bool,
        /// 갈린 쌍 TSV
        #[arg(long)]
        out: PathBuf,
    },
    /// 두 판정(A·B)을 합친다: 같으면 그 등급, 갈리면 셋째 판정(C)과 세 등급의 중앙값. 합친 qrels 옆에
    /// `<out>.meta.json`(입력 sha256·판정 조건·쌍 수)을 쓴다
    Median {
        /// `hapax-bench judge` 출력 폴더 A·B, 그리고 갈린 쌍의 셋째 판정 C(갈린 쌍이 없으면 생략). A·B 는 서로
        /// 다른 판정자가 같은 묶음·조건으로 판정한 것이어야 하고, C 는 A·B 와 다른 판정자(실제 모델)이면서 A 와 같은
        /// 조건이며 그 묶음이 `pool --like` 로 A 의 묶음을 가리켜야 한다
        #[arg(long = "judged")]
        judged: Vec<PathBuf>,
        /// 판정 집합(qrels) A·B(·C). 판정 조건은 견주지 않는다(--judged 대신 쓸 때만)
        #[arg(long = "qrels", conflicts_with = "judged")]
        qrels: Vec<PathBuf>,
        /// 덜 판정한 질의(summary.json 의 pending)가 있는 판정 폴더도 받는다(없으면 멈춘다). 받아도 폴더별 수를
        /// 표준 출력에 쓴다. --judged 에만 쓴다
        #[arg(long)]
        allow_pending: bool,
        /// 합친 qrels
        #[arg(long)]
        out: PathBuf,
    },
    /// run 들의 상위 N 합집합에서 판정 없는 쌍을 `qid<TAB>docid`(qid·docid 순, 머리 줄 없음)로 쓴다
    /// (`hapax-bench pool --depth 0 --extra` 의 입력). 표준 출력에 쌍 수·run 마다 기여·입력 sha256 을 JSON 으로 낸다
    Unjudged {
        /// 이미 한 판정(qrels). 여러 번 주면 합집합이다. 등급(0 포함)이 있으면 판정한 쌍이고, 같은 쌍이 여러 파일에
        /// 같은 등급이면 하나로, 다른 등급이면 오류다
        #[arg(long = "qrels", required = true)]
        qrels: Vec<PathBuf>,
        /// TREC run. 여러 번 줄 수 있다. 이름은 파일 이름에서 확장자를 뗀 것이고 겹치면 안 된다
        #[arg(long = "run", required = true)]
        runs: Vec<PathBuf>,
        /// 질의마다 run 하나에서 볼 상위 수. `eval` 의 지표 `@N` 이 보는 문서와 같다(rank 순서, 같은 rank 는 파일 순서)
        #[arg(long)]
        depth: usize,
        /// 질의 파일(`qid<TAB>질의`, `hapax-bench pool --topics` 와 같은 꼴). 그 질의만 보고, run 에 그 밖의 질의가
        /// 있으면 멈춘다(잠금 질의가 섞인 run 을 막는다)
        #[arg(long)]
        topics: PathBuf,
        /// 조건 파일(`<run>.cond.json`)이 없는 run 도 받는다(MIRACL tantivy 기준선·`core-fuse`·옛 run). 없으면 멈춘다. 받으면 stderr 에 알리고
        /// JSON `conditions_checked` 가 false 다
        #[arg(long)]
        allow_missing_conditions: bool,
        /// 노트 사본 지문(판정 묶음 `pool.json` 의 `snapshot`, `notes:` 없이). 주면 조건 파일이 있는 모든 run 의
        /// `condition.corpus` 가 `notes:<값>` 이어야 한다
        #[arg(long)]
        corpus: Option<String>,
        /// 판정 없는 쌍 TSV. 입력 파일과 같으면 멈춘다. 다 검사한 뒤 임시 파일에 써서 옮기고, 실패하면 옛 파일을 지운다
        #[arg(long)]
        out: PathBuf,
    },
}

/// `--judged`(판정 폴더) 또는 `--qrels`(파일)로 받은 판정들을 읽는다. 수가 `counts` 밖이면 `usage` 로 멈춘다.
/// 파일로 받으면 조건을 견주지 못했다고 stderr 에 알린다.
fn load_judgments(
    judged: &[PathBuf],
    qrels: &[PathBuf],
    counts: std::ops::RangeInclusive<usize>,
    usage: &str,
) -> Result<Vec<judged::Judged>> {
    if judged.is_empty() {
        ensure!(counts.contains(&qrels.len()), "{usage}");
        eprintln!(
            "판정 조건을 확인하지 않았다 — --qrels 는 qrels 파일만 읽는다(두 파일이 바이트까지 같은지만 본다). 판정 폴더를 --judged 로 주면 사본·기준·플래그·CLI 판·환경·발췌 규칙·묶음을 견준다"
        );
        qrels.iter().map(|path| judged::read_qrels(path)).collect()
    } else {
        ensure!(counts.contains(&judged.len()), "{usage}");
        judged.iter().map(|dir| judged::read_folder(dir)).collect()
    }
}

/// `--allow-pending` 으로 받은 덜 판정한 질의 수를 표준 출력에 쓴다(조용히 빠지지 않게).
fn print_pending(pending: Option<String>) {
    if let Some(list) = pending {
        println!("덜 판정한 질의(pending): {list} — --allow-pending 이라 그 질의 없이 진행한다");
    }
}

/// `path` 옆에 붙일 `<path>.meta.json` 경로.
fn meta_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".meta.json");
    PathBuf::from(name)
}

/// 지표 목록의 중복을 지운다(처음 나온 순서 유지).
fn unique(metrics: Vec<Metric>) -> Vec<Metric> {
    let mut seen = HashSet::new();
    metrics.into_iter().filter(|m| seen.insert(*m)).collect()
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
                unique(metrics)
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
                unique(metrics)
            };
            let config = CompareConfig {
                bootstrap,
                permutations,
                seed,
                margin,
                ..CompareConfig::default()
            };
            config.validate()?;
            let qrels = Qrels::from_path(&qrels)?;
            let mut all = vec![base];
            all.extend(runs);
            let mut evaluations = evaluate_all(&qrels, &all, &metrics)?;
            let (base_name, base_eval) = evaluations.remove(0);
            let report = compare(&base_name, &base_eval, &evaluations, &metrics, &config)?;
            let mut out = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &report)?;
                writeln!(out)?;
            } else {
                print_compare_table(&mut out, &report)?;
            }
        }
        Command::Paired {
            a,
            b,
            value_error,
            drop_top,
            bootstrap,
            permutations,
            seed,
            json,
        } => {
            ensure!(
                value_error.is_finite() && value_error >= 0.0,
                "--value-error 는 0 이상의 유한한 수다"
            );
            let config = CompareConfig {
                bootstrap,
                permutations,
                seed,
                ..CompareConfig::default()
            };
            let a_values = hapax_eval::paired::read_values(&a)?;
            let b_values = hapax_eval::paired::read_values(&b)?;
            let result = paired(&a_values, &b_values, value_error, drop_top, &config)?;
            let mut out = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &result)?;
                writeln!(out)?;
            } else {
                print_paired(&mut out, &result)?;
            }
        }
        Command::Agree { qrels, json } => {
            ensure!(qrels.len() == 2, "--qrels 는 정확히 두 번 준다");
            let a = Qrels::from_path(&qrels[0])?;
            let b = Qrels::from_path(&qrels[1])?;
            let result = agreement(&a, &b);
            ensure!(
                result.pairs > 0,
                "두 판정 집합에 공통 (qid, docid) 쌍이 없다"
            );
            let mut out = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut out, &result)?;
                writeln!(out)?;
            } else {
                print_agreement(&mut out, &result)?;
            }
        }
        Command::Disagree {
            judged,
            qrels,
            allow_pending,
            out,
        } => {
            ensure!(
                !allow_pending || !judged.is_empty(),
                "--allow-pending 은 판정 폴더(--judged)에만 쓴다 — --qrels 는 판정 조건(pending)을 모른다"
            );
            let inputs = load_judgments(
                &judged,
                &qrels,
                2..=2,
                "--judged(또는 --qrels)는 정확히 두 번 준다",
            )?;
            let (a, b) = (&inputs[0], &inputs[1]);
            // 순서: 같은 판정자 → pending → 같은 묶음. 한쪽만 덜 판정했으면 묶음 검사가 "한쪽에만 있는 질의"로
            // 멈추는데, 처방은 묶음을 다시 만드는 것이 아니라 마저 판정하는 것이다(PR #12 리뷰).
            judged::check_two_judges(a, b, ("A", "B"))?;
            let pending = judged::check_pending(&inputs, allow_pending)?;
            if let (Some(ca), Some(cb)) = (&a.condition, &b.condition) {
                judged::check_same_packets(ca, cb)?;
            }
            print_pending(pending);
            let found = merge::disagreements(&a.qrels, &b.qrels)?;
            write_file(&out, |file| merge::write_pairs(file, &found.split))?;
            println!(
                "쌍 {} · 갈린 쌍 {} ({:.1}%) → {}",
                found.pairs,
                found.split.len(),
                found.rate() * 100.0,
                out.display()
            );
        }
        Command::Median {
            judged,
            qrels,
            allow_pending,
            out,
        } => {
            ensure!(
                !allow_pending || !judged.is_empty(),
                "--allow-pending 은 판정 폴더(--judged)에만 쓴다 — --qrels 는 판정 조건(pending)을 모른다"
            );
            let inputs = load_judgments(
                &judged,
                &qrels,
                2..=3,
                "--judged(또는 --qrels)는 A·B 두 번, 셋째 판정이 있으면 세 번 준다",
            )?;
            // 순서: 같은 판정자(A·B, C 가 있으면 A·C·B·C) → pending → 같은 묶음 → 셋째(disagree 와 같은 까닭).
            judged::check_two_judges(&inputs[0], &inputs[1], ("A", "B"))?;
            if let Some(c) = inputs.get(2) {
                // 셋째 판정자가 A 나 B 와 같은 모델이면 갈린 쌍의 중앙값이 그쪽으로 기운다.
                judged::check_two_judges(&inputs[0], c, ("A", "C"))?;
                judged::check_two_judges(&inputs[1], c, ("B", "C"))?;
            }
            let pending = judged::check_pending(&inputs, allow_pending)?;
            if let (Some(ca), Some(cb)) = (&inputs[0].condition, &inputs[1].condition) {
                judged::check_same_packets(ca, cb)?;
                if let Some(cc) = inputs.get(2).and_then(|c| c.condition.as_ref()) {
                    judged::check_third(ca, cc)?;
                }
            }
            print_pending(pending);
            let merged = merge::median(
                &inputs[0].qrels,
                &inputs[1].qrels,
                inputs.get(2).map(|c| &c.qrels),
            )?;
            write_file(&out, |file| merge::write_qrels(file, &merged.grades))?;
            // 무엇을 합쳤는지: 입력 파일 sha256, 판정 폴더의 조건(모델 포함), 쌍 수.
            let meta = json!({
                "checked": !judged.is_empty(),
                "allow_pending": allow_pending,
                "inputs": inputs
                    .iter()
                    .zip(["A", "B", "C"])
                    .map(|(input, role)| json!({
                        "role": role,
                        "qrels": input.qrels_path.display().to_string(),
                        "sha256": input.qrels_sha256,
                        "condition": input.condition,
                    }))
                    .collect::<Vec<_>>(),
                "merged": merged,
            });
            let meta_out = meta_path(&out);
            std::fs::write(&meta_out, serde_json::to_string_pretty(&meta)? + "\n")
                .with_context(|| format!("{} 를 쓰지 못했다", meta_out.display()))?;
            println!(
                "쌍 {} · A·B 같음 {} · 갈려 중앙값 {}(셋째 등급 {}) · 셋째 판정에 있었지만 A·B 가 같아 쓰지 않음 {} → {}",
                merged.pairs,
                merged.agreed,
                merged.resolved,
                merged.resolved_to_third,
                merged.third_unused,
                out.display()
            );
        }
        Command::Unjudged {
            qrels,
            runs,
            depth,
            topics,
            allow_missing_conditions,
            corpus,
            out,
        } => {
            // 입력을 덮어쓰지 않는다. 이 검사에서 멈출 때는 `out`(= 입력)을 지우지 않는다.
            let conds: Vec<PathBuf> = runs.iter().map(|run| condition_path(run)).collect();
            let inputs: Vec<&Path> = qrels
                .iter()
                .chain(&runs)
                .chain(&conds)
                .chain(std::iter::once(&topics))
                .map(PathBuf::as_path)
                .collect();
            check_out_is_not_input(&out, &inputs)?;
            let options = UnjudgedOptions {
                depth,
                allow_missing_conditions,
                corpus: corpus.as_deref(),
            };
            // `run_unjudged` 는 목록을 `out` 으로 옮기는 것이 마지막 단계다. 그래서 여기서 오류면 `out` 은 아직 옛
            // 파일(이 실행이 쓴 것이 아니다)이다.
            let report = match run_unjudged(&qrels, &runs, &topics, &out, &options) {
                Ok(report) => report,
                Err(error) => {
                    // 실패했는데 옛 목록이 남아 있으면 그것이 `pool --extra` 로 넘어갈 수 있다.
                    if out.exists() {
                        match std::fs::remove_file(&out) {
                            Ok(()) => eprintln!("멈춰서 옛 {} 를 지웠다", out.display()),
                            Err(e) => {
                                eprintln!("멈췄는데 옛 {} 를 지우지 못했다: {e}", out.display())
                            }
                        }
                    }
                    return Err(error);
                }
            };
            // 목록은 이미 제자리다. 표준 출력 오류(닫힌 파이프 등)는 목록을 지우지 않고 오류만 낸다.
            let mut stdout = io::stdout().lock();
            stdout.write_all(report.as_bytes())?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// 파일을 읽어 (바이트, sha256) 을 돌려준다.
fn read_with_sha256(path: &Path) -> Result<(Vec<u8>, String)> {
    use sha2::Digest as _;
    let bytes =
        std::fs::read(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    let sha = format!("{:x}", sha2::Sha256::digest(&bytes));
    Ok((bytes, sha))
}

/// run 옆의 조건 파일 경로(`<run>.cond.json`, `hapax-bench` 가 쓰는 이름).
fn condition_path(run: &Path) -> PathBuf {
    let mut name = run.as_os_str().to_owned();
    name.push(".cond.json");
    PathBuf::from(name)
}

/// `out` 이 이미 있고 입력 가운데 하나와 같은 파일이면(canonicalize) 멈춘다.
fn check_out_is_not_input(out: &Path, inputs: &[&Path]) -> Result<()> {
    let Ok(target) = std::fs::canonicalize(out) else {
        return Ok(());
    };
    for input in inputs {
        if std::fs::canonicalize(input).is_ok_and(|path| path == target) {
            anyhow::bail!(
                "--out {} 가 입력 {} 와 같은 파일이다 — 입력을 덮어쓰지 않는다",
                out.display(),
                input.display()
            );
        }
    }
    Ok(())
}

struct UnjudgedOptions<'a> {
    depth: usize,
    allow_missing_conditions: bool,
    /// `--corpus`(`pool.json` 의 `snapshot`).
    corpus: Option<&'a str>,
}

/// 검사·계산을 마치고 목록을 `out` 에 쓴 뒤(마지막 단계), 표준 출력에 낼 JSON 글을 돌려준다.
fn run_unjudged(
    qrels_paths: &[PathBuf],
    run_paths: &[PathBuf],
    topics_path: &Path,
    out: &Path,
    options: &UnjudgedOptions<'_>,
) -> Result<String> {
    let depth = options.depth;
    let expected_corpus = options.corpus.map(unjudged::notes_corpus).transpose()?;
    let names: Vec<String> = run_paths.iter().map(|p| run_name(p)).collect();
    unjudged::check_unique_names(names.iter().map(String::as_str))?;
    let mut qrels_files = Vec::new();
    for path in qrels_paths {
        let (bytes, sha) = read_with_sha256(path)?;
        let parsed =
            Qrels::parse(&bytes[..]).with_context(|| format!("qrels {}", path.display()))?;
        qrels_files.push((path, sha, parsed));
    }
    let (topics_bytes, topics_sha) = read_with_sha256(topics_path)?;
    let topics_text = unjudged::utf8(&topics_bytes, &topics_path.display().to_string())?;
    let topics = unjudged::read_topics(topics_text)
        .with_context(|| format!("질의 파일 {}", topics_path.display()))?;
    let mut run_files = Vec::new();
    for (path, name) in run_paths.iter().zip(&names) {
        let (bytes, sha) = read_with_sha256(path)?;
        let run = Run::parse(&bytes[..]).with_context(|| format!("run {}", path.display()))?;
        let warnings = run.warnings();
        for (count, what) in [
            (
                warnings.queries_with_tied_ranks,
                "질의에 같은 rank 가 있어 파일 순서로 풀었다",
            ),
            (
                warnings.queries_with_score_inversions,
                "질의에서 rank 순서와 score 순서가 어긋난다(rank 순서로 상위를 골랐다)",
            ),
            (
                warnings.queries_with_score_ties,
                "질의에 score 동점이 있다(rank 순서로 상위를 골랐다)",
            ),
        ] {
            if count > 0 {
                eprintln!("[{name}] {count}개 — {what}");
            }
        }
        let cond_path = condition_path(path);
        let condition: Option<serde_json::Value> = if cond_path.exists() {
            let text = std::fs::read_to_string(&cond_path)
                .with_context(|| format!("{} 를 읽지 못했다", cond_path.display()))?;
            Some(
                serde_json::from_str(&text)
                    .with_context(|| format!("{} 를 읽지 못했다", cond_path.display()))?,
            )
        } else {
            ensure!(
                options.allow_missing_conditions,
                "[{name}] 조건 파일 {} 가 없다 — 사본·질의 파일·run 바이트를 견줄 수 없다. run 을 복사했으면 조건 파일도 \
                 같이 옮겨라. 조건 파일이 없는 run(MIRACL tantivy 기준선·core-fuse·옛 run)이면 --allow-missing-conditions 를 준다",
                cond_path.display()
            );
            eprintln!(
                "[{name}] 조건 파일 {} 가 없다 — --allow-missing-conditions 라 사본·질의 파일·run 바이트를 견주지 않고 넘어간다",
                cond_path.display()
            );
            None
        };
        run_files.push((path, sha, run, condition));
    }
    let file_names: Vec<Option<String>> = run_paths
        .iter()
        .map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    let sources: Vec<unjudged::RunSource<'_>> = run_files
        .iter()
        .zip(&names)
        .zip(&file_names)
        .map(|(((_, sha, _, cond), name), file)| unjudged::RunSource {
            name,
            file: file.as_deref(),
            sha256: sha,
            condition: cond.as_ref(),
        })
        .collect();
    let corpus = unjudged::check_conditions(&sources, &topics_sha)?;
    if let Some(expected) = &expected_corpus {
        unjudged::check_corpus(&sources, expected)?;
    }
    let conditions_checked = sources.iter().all(|s| s.condition.is_some());
    let labelled: Vec<(String, &Qrels)> = qrels_files
        .iter()
        .map(|(path, _, q)| (path.display().to_string(), q))
        .collect();
    let judged = unjudged::judged_union(&labelled)?;
    let runs: Vec<(String, &Run)> = names
        .iter()
        .cloned()
        .zip(run_files.iter().map(|(_, _, run, _)| run))
        .collect();
    let found = unjudged::unjudged(&judged, &runs, &topics, depth)?;
    for count in &found.runs {
        if count.missing_queries > 0 {
            eprintln!(
                "[{}] {}개 — run 에 없는 질의다(그 질의에서 이 run 은 아무것도 올리지 않았다)",
                count.run, count.missing_queries
            );
        }
    }
    let report = json!({
        "depth": found.depth,
        "queries": found.queries,
        "pairs": found.pairs,
        "judged": found.judged,
        "unjudged": found.unjudged,
        "queries_with_unjudged": found.queries_with_unjudged,
        "conditions_checked": conditions_checked,
        "corpus": corpus,
        "corpus_expected": expected_corpus,
        "runs": run_files
            .iter()
            .zip(&found.runs)
            .map(|((path, sha, _, cond), count)| json!({
                "run": count.run,
                "path": path.display().to_string(),
                "sha256": sha,
                "condition": cond.as_ref().map(|c| &c["condition"]),
                "top_pairs": count.top_pairs,
                "unjudged": count.unjudged,
                "unjudged_only": count.unjudged_only,
                "missing_queries": count.missing_queries,
            }))
            .collect::<Vec<_>>(),
        "qrels": qrels_files
            .iter()
            .map(|(path, sha, _)| json!({"path": path.display().to_string(), "sha256": sha}))
            .collect::<Vec<_>>(),
        "topics": {"path": topics_path.display().to_string(), "sha256": topics_sha},
        "out": out.display().to_string(),
    });
    let report = serde_json::to_string_pretty(&report)? + "\n";
    // 임시 파일에 다 쓴 뒤 옮긴다(쓰다 멈추면 반쪽 목록이 남지 않는다).
    let mut tmp_name = out.as_os_str().to_owned();
    tmp_name.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let written = write_file(&tmp, |file| merge::write_pairs(file, &found.list)).and_then(|()| {
        std::fs::rename(&tmp, out)
            .with_context(|| format!("{} 를 {} 로 옮기지 못했다", tmp.display(), out.display()))
    });
    if let Err(error) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(report)
}

/// 파일을 만들어 `write` 로 채운다.
fn write_file(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>,
) -> Result<()> {
    let file =
        File::create(path).with_context(|| format!("{} 를 만들지 못했다", path.display()))?;
    let mut out = BufWriter::new(file);
    write(&mut out)?;
    out.flush()?;
    Ok(())
}

fn print_paired(out: &mut impl Write, r: &Paired) -> Result<()> {
    writeln!(
        out,
        "단위 {} · A {} · B {} · Δ(B−A) {} ({}) · 95% CI [{}, {}] · p {} · σ_d {} · 검출 한계 {}",
        r.n,
        fmt_value(r.a_mean),
        fmt_value(r.b_mean),
        fmt_signed(r.delta),
        if r.relative.is_finite() {
            format!("{:+.1}%", r.relative * 100.0)
        } else {
            "—".to_owned()
        },
        fmt_signed(r.ci_low),
        fmt_signed(r.ci_high),
        fmt_value(r.p),
        fmt_value(r.sd_diff),
        fmt_value(r.mde)
    )?;
    Ok(())
}

fn print_agreement(out: &mut impl Write, r: &Agreement) -> Result<()> {
    writeln!(
        out,
        "공통 쌍 {} (a 에만 {}, b 에만 {}) · 일치율 {} · κ {} · 선형 가중 κ {} · 이차 가중 κ {}",
        r.pairs,
        r.only_a,
        r.only_b,
        fmt_value(r.exact),
        fmt_value(r.kappa),
        fmt_value(r.kappa_linear),
        fmt_value(r.kappa_quadratic)
    )?;
    writeln!(out, "혼동표 (a 등급, b 등급, 쌍 수):")?;
    for (ga, gb, n) in &r.confusion {
        writeln!(out, "  {ga:>3} {gb:>3} {n:>6}")?;
    }
    Ok(())
}

fn run_name(path: &Path) -> String {
    path.file_stem().map_or_else(
        || path.display().to_string(),
        |s| s.to_string_lossy().into_owned(),
    )
}

/// run 들을 평가한다. 이름이 겹치거나 평가 질의가 0개면 오류다.
fn evaluate_all(
    qrels: &Qrels,
    runs: &[PathBuf],
    metrics: &[Metric],
) -> Result<Vec<(String, Evaluation)>> {
    let mut names = HashSet::new();
    for path in runs {
        let name = run_name(path);
        ensure!(
            names.insert(name.clone()),
            "run 이름 {name:?} 가 겹친다({}) — 파일 이름을 다르게 해라",
            path.display()
        );
    }
    runs.iter()
        .map(|path| {
            let run = Run::from_path(path)?;
            let evaluation = Evaluation::new(qrels, &run, metrics);
            let name = run_name(path);
            ensure!(
                !evaluation.qids.is_empty(),
                "[{name}] 평가 질의가 0개다 — qrels 에 정답(등급 > 0)이 있는지 확인해라"
            );
            let warnings = run.warnings();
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
                (
                    warnings.queries_with_tied_ranks,
                    "질의에 같은 rank 가 있어 파일 순서로 풀었다",
                ),
                (
                    warnings.queries_with_score_inversions,
                    "질의에서 rank 순서와 score 순서가 어긋난다(rank 순서로 평가했다)",
                ),
                (
                    warnings.queries_with_score_ties,
                    "질의에 score 동점이 있다(rank 순서로 평가했다. trec_eval 은 docid 로 다시 정렬한다)",
                ),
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
                "qrels_fingerprint": format!("{:016x}", evaluation.qrels_fingerprint),
            })
        })
        .collect();
    serde_json::to_writer_pretty(&mut *out, &rows)?;
    writeln!(out)?;
    Ok(())
}

fn print_compare_table(out: &mut impl Write, report: &Report) -> Result<()> {
    let n = report.comparisons.first().map_or(0, |c| c.n);
    let level = report.config.level * 100.0;
    writeln!(
        out,
        "기준 {} · 질의 {n} · bootstrap {} · 시드 {} · Holm 은 지표마다 run 묶음(m 열)",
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
        "{:<width$}  {:<10}  {:>7}  {:>7}  {:>8}  {:>19}  {:>7}  {:>7}  {:>2}  {:>6}  {:>6}",
        "run",
        "metric",
        "base",
        "run",
        "delta",
        format!("{level}% CI"),
        "p",
        "p_holm",
        "m",
        "sd_d",
        "mde"
    )?;
    for c in &report.comparisons {
        let ci = format!("[{}, {}]", fmt_signed(c.ci_low), fmt_signed(c.ci_high));
        writeln!(
            out,
            "{:<width$}  {:<10}  {:>7}  {:>7}  {:>8}  {:>19}  {:>7}  {:>7}  {:>2}  {:>6}  {:>6}",
            c.run,
            c.metric.to_string(),
            fmt_value(c.base_mean),
            fmt_value(c.run_mean),
            fmt_signed(c.delta),
            ci,
            fmt_value(c.p),
            fmt_value(c.p_holm),
            c.holm_family,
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
    if let Some(note) = &report.verdict_note {
        writeln!(out, "{note}")?;
    }
    Ok(())
}
