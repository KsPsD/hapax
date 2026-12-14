//! 필드 통계: `notes-field-stats`(얼린 노트 사본)·`field-stats`(MIRACL). 필드 규칙([`hapax_core::fields`])으로 나눈
//! 말뭉치의 집계를 낸다. **집계만 낸다** — 문서별 값·줄·제목·경로·단어는 내지 않는다.
//!
//! 분석기마다:
//!
//! - 문서 길이(글 전체를 한 번에 분석한 토큰 수): Σdl, avgdl, p50·p90·p99·최대, `r × avgdl` 을 넘는 문서 수와 그
//!   토큰 비중(r = 5.07 은 (k1, b) = (1.2, 0.75), 12.73 은 (0.9, 0.4) 에서 BM25 가 LB2 를 어기는 길이).
//! - I-9 불일치 문서 수: 어느 layout 이든 필드 토큰 열을 위치 순으로 합친 열이 글 전체 분석 열(단어·위치)과 다른 문서.
//!   I-1 위반 문서 수: 필드 길이 합 ≠ dl.
//! - layout·필드마다: 가진 문서 수(길이 > 0)·비율, 평균(모든 문서로 나눈다), p50·p90·p99·최대, 토큰 비중(Σ len_f / Σdl).
//! - 필드 블록 항목 수: (단어, 문서) 쌍 가운데 본문 밖 필드에서 tf > 0 인 쌍의 수. 전체 포스팅 수(서로 다른 (단어, 문서)
//!   쌍)와 함께 낸다. 필드마다의 항목 수(그 필드에서 tf > 0 인 쌍, `entries`)도 낸다.
//! - 분석 시간: 글 전체 분석과 layout 별 줄 단위 분석([`Layout::tokens`], 줄 → 필드 배정 포함)의 스레드 시간 합(문서마다
//!   잰 시간의 합)과 그 비.
//!
//! 분위수는 선형 보간(Hyndman–Fan 7형, [`hapax_eval::stats::quantile_sorted`])이다.

use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use hapax_core::analysis::{Analyzer, Arm, Token, hex};
use hapax_core::fields::{FieldTokens, Layout};
use hapax_eval::stats::quantile_sorted;
use rayon::prelude::*;
use serde_json::{Value, json};

use crate::{arms, miracl, notes};

/// 긴 문서 문턱(× avgdl): (1.2, 0.75) 와 (0.9, 0.4) 에서 BM25 가 LB2 를 어기는 길이.
pub const LONG_RATIOS: [f64; 2] = [5.07, 12.73];

/// 한 번에 분석하는 문서 수(메모리 상한).
const BATCH: usize = 65_536;

#[derive(clap::Args)]
pub struct Args {
    /// 분석기(여러 번 줄 수 있다)
    #[arg(long = "arm", value_enum, required = true)]
    pub arms: Vec<arms::EngineArm>,
    /// layout(여러 번 줄 수 있다)
    #[arg(long = "layout", value_enum, required = true)]
    pub layouts: Vec<Layout>,
    #[arg(long, default_value_t = 4)]
    pub threads: usize,
}

/// `notes-field-stats`: 얼린 노트 사본(`base/snapshot.jsonl`)의 필드 통계.
pub fn notes(base: &Path, args: &Args) -> Result<Value> {
    let snapshot = notes::read_snapshot(base)?;
    let texts: Vec<&str> = snapshot.passages.iter().map(|p| p.text.as_str()).collect();
    let mut report = stats(&texts, args)?;
    report["corpus"] = json!({ "kind": "notes", "snapshot": snapshot.fingerprint });
    Ok(report)
}

/// `field-stats`: MIRACL 말뭉치(`compose` 한 `title\ntext`)의 필드 통계. `every` 개에 하나(0번부터)만 본다.
pub fn miracl(data: &Path, args: &Args, every: usize) -> Result<Value> {
    ensure!(every >= 1, "--every 는 1 이상이다");
    miracl::verify(data)?;
    let passages = miracl::read_corpus(data)?;
    let texts: Vec<&str> = passages
        .iter()
        .step_by(every)
        .map(|p| p.text.as_str())
        .collect();
    let mut report = stats(&texts, args)?;
    report["corpus"] = json!({
        "kind": "miracl-ko",
        "passages": passages.len(),
        "every": every,
    });
    Ok(report)
}

/// 문서 하나의 layout 별 값.
struct LayoutDoc {
    lengths: Vec<u32>,
    /// 필드마다 서로 다른 단어 수.
    entries: Vec<u32>,
    /// 본문 밖 필드에 나온 서로 다른 단어 수.
    outside: u32,
    /// 서로 다른 단어 수.
    postings: u32,
    secs: f64,
}

/// 문서 하나의 값.
struct DocStats {
    dl: u32,
    /// 어느 layout 의 합친 필드 열이 전체 분석 열과 다르다(I-9).
    mismatch: bool,
    /// 어느 layout 의 필드 길이 합이 dl 과 다르다(I-1).
    length_violation: bool,
    whole_secs: f64,
    layouts: Vec<LayoutDoc>,
}

pub fn stats(texts: &[&str], args: &Args) -> Result<Value> {
    ensure!(!texts.is_empty(), "문서가 없다");
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(args.threads.max(1))
        .build()
        .context("분석 스레드를 만들지 못했다")?;
    let layouts: Vec<Layout> = dedup(&args.layouts);
    let mut arm_reports = Vec::new();
    for arm in dedup(&args.arms.iter().map(|a| a.arm()).collect::<Vec<_>>()) {
        let analyzer = Analyzer::new(arm)?;
        let start = Instant::now();
        let mut docs = Vec::with_capacity(texts.len());
        for batch in texts.chunks(BATCH) {
            let part = pool.install(|| {
                batch
                    .par_iter()
                    .map(|text| doc_stats(&analyzer, &layouts, text))
                    .collect::<Result<Vec<_>>>()
            })?;
            docs.extend(part);
        }
        let wall_secs = start.elapsed().as_secs_f64();
        eprintln!(
            "{}: 문서 {}개 {wall_secs:.1}s ({} 스레드)",
            arm.name(),
            docs.len(),
            args.threads
        );
        arm_reports.push(arm_report(arm, &analyzer, &layouts, &docs, wall_secs)?);
    }
    Ok(json!({
        "docs": texts.len(),
        "threads": args.threads,
        "arms": arm_reports,
    }))
}

fn dedup<T: PartialEq + Copy>(items: &[T]) -> Vec<T> {
    let mut out: Vec<T> = Vec::new();
    for &item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

fn doc_stats(analyzer: &Analyzer, layouts: &[Layout], text: &str) -> Result<DocStats> {
    let start = Instant::now();
    let whole = analyzer.tokens(text)?;
    let whole_secs = start.elapsed().as_secs_f64();
    let mut mismatch = false;
    let mut length_violation = false;
    let mut out = Vec::with_capacity(layouts.len());
    for &layout in layouts {
        let start = Instant::now();
        let fields = layout.tokens(analyzer, text)?;
        let secs = start.elapsed().as_secs_f64();
        mismatch |= !same_sequence(&fields, &whole);
        let lengths = fields.lengths();
        length_violation |= lengths.iter().map(|&l| l as u64).sum::<u64>() != whole.len() as u64;
        let body = layout.body() as usize;
        let mut all: HashSet<&str> = HashSet::new();
        let mut outside: HashSet<&str> = HashSet::new();
        let mut entries = Vec::with_capacity(fields.fields.len());
        for (f, tokens) in fields.fields.iter().enumerate() {
            let mut own: HashSet<&str> = HashSet::new();
            for token in tokens {
                own.insert(&token.text);
                all.insert(&token.text);
                if f != body {
                    outside.insert(&token.text);
                }
            }
            entries.push(own.len() as u32);
        }
        out.push(LayoutDoc {
            lengths,
            entries,
            outside: outside.len() as u32,
            postings: all.len() as u32,
            secs,
        });
    }
    Ok(DocStats {
        dl: whole.len() as u32,
        mismatch,
        length_violation,
        whole_secs,
        layouts: out,
    })
}

/// 필드 열을 위치 순으로 합친 열이 `whole` 과 같은가(단어·위치). 같은 위치의 토큰은 한 줄 안이라 한 필드에 있고,
/// 필드 안에서는 줄 순서 그대로다.
pub fn same_sequence(fields: &FieldTokens, whole: &[Token]) -> bool {
    let total: usize = fields.fields.iter().map(Vec::len).sum();
    if total != whole.len() {
        return false;
    }
    let mut cursors = vec![0usize; fields.fields.len()];
    for expected in whole {
        let next = fields
            .fields
            .iter()
            .enumerate()
            .filter_map(|(f, tokens)| tokens.get(cursors[f]).map(|t| (t.position, f)))
            .min();
        let Some((_, f)) = next else {
            return false;
        };
        if fields.fields[f][cursors[f]] != *expected {
            return false;
        }
        cursors[f] += 1;
    }
    true
}

fn spread(values: &mut [f64]) -> Value {
    values.sort_unstable_by(f64::total_cmp);
    json!({
        "p50": quantile_sorted(values, 0.50),
        "p90": quantile_sorted(values, 0.90),
        "p99": quantile_sorted(values, 0.99),
        "max": values.last().copied().unwrap_or(f64::NAN),
    })
}

fn arm_report(
    arm: Arm,
    analyzer: &Analyzer,
    layouts: &[Layout],
    docs: &[DocStats],
    wall_secs: f64,
) -> Result<Value> {
    let n = docs.len() as f64;
    let sum_dl: u64 = docs.iter().map(|d| d.dl as u64).sum();
    let avgdl = sum_dl as f64 / n;
    let mut dls: Vec<f64> = docs.iter().map(|d| d.dl as f64).collect();
    let long: Vec<Value> = LONG_RATIOS
        .iter()
        .map(|&ratio| {
            let threshold = ratio * avgdl;
            let over: Vec<u64> = docs
                .iter()
                .filter(|d| d.dl as f64 > threshold)
                .map(|d| d.dl as u64)
                .collect();
            json!({
                "ratio": ratio,
                "threshold": threshold,
                "docs": over.len(),
                "docs_share": over.len() as f64 / n,
                "token_share": over.iter().sum::<u64>() as f64 / sum_dl as f64,
            })
        })
        .collect();
    let whole_secs: f64 = docs.iter().map(|d| d.whole_secs).sum();
    let mut layout_reports = Vec::new();
    for (i, &layout) in layouts.iter().enumerate() {
        let mut fields = Vec::new();
        for (f, field) in layout.fields().iter().enumerate() {
            let lengths: Vec<u64> = docs
                .iter()
                .map(|d| d.layouts[i].lengths[f] as u64)
                .collect();
            let total: u64 = lengths.iter().sum();
            let with = lengths.iter().filter(|&&l| l > 0).count();
            let entries: u64 = docs.iter().map(|d| d.layouts[i].entries[f] as u64).sum();
            let mut values: Vec<f64> = lengths.iter().map(|&l| l as f64).collect();
            fields.push(json!({
                "field": field.name(),
                "number": f,
                "docs_with": with,
                "docs_with_share": with as f64 / n,
                "tokens": total,
                "entries": entries,
                "mean": total as f64 / n,
                "mean_where_present": if with > 0 { total as f64 / with as f64 } else { 0.0 },
                "length": spread(&mut values),
                "token_share": total as f64 / sum_dl as f64,
            }));
        }
        let outside: u64 = docs.iter().map(|d| d.layouts[i].outside as u64).sum();
        let postings: u64 = docs.iter().map(|d| d.layouts[i].postings as u64).sum();
        let secs: f64 = docs.iter().map(|d| d.layouts[i].secs).sum();
        layout_reports.push(json!({
            "layout": layout.name(),
            "fingerprint": hex(&layout.fingerprint()),
            "fields": fields,
            "field_block_entries": outside,
            "postings": postings,
            "field_block_share": outside as f64 / postings as f64,
            "per_line_thread_secs": secs,
            "per_line_over_whole": secs / whole_secs,
        }));
    }
    Ok(json!({
        "arm": arm.name(),
        "analysis_fingerprint": hex(&analyzer.fingerprint()?),
        "sum_dl": sum_dl,
        "avgdl": avgdl,
        "dl": spread(&mut dls),
        "long": long,
        "i9_mismatched_docs": docs.iter().filter(|d| d.mismatch).count(),
        "i1_violating_docs": docs.iter().filter(|d| d.length_violation).count(),
        "whole_thread_secs": whole_secs,
        "wall_secs": wall_secs,
        "layouts": layout_reports,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(arms: &[arms::EngineArm], layouts: &[Layout]) -> Args {
        Args {
            arms: arms.to_vec(),
            layouts: layouts.to_vec(),
            threads: 2,
        }
    }

    /// 손으로 센 값: ws, layout `note`·`first-line`.
    #[test]
    fn counts_fields_postings_and_long_docs() {
        let texts = [
            "가 a\n# 가 b\n본문 a a", // title 4(가 a 가 b), body 3 / 서로 다른 단어 4, 본문 밖 3(가 a b)
            "나\n## 둘\nc",           // title 1, heading 1, body 1 / 3, 밖 2
            "다",                     // title 1 / 1, 밖 1
        ];
        let report = stats(
            &texts,
            &args(&[arms::EngineArm::Ws], &[Layout::Note, Layout::FirstLine]),
        )
        .unwrap();
        let arm = &report["arms"][0];
        assert_eq!(arm["sum_dl"], 11);
        assert_eq!(arm["i9_mismatched_docs"], 0);
        assert_eq!(arm["i1_violating_docs"], 0);
        let note = &arm["layouts"][0];
        assert_eq!(note["layout"], "note");
        assert_eq!(note["fields"][0]["tokens"], 6);
        assert_eq!(note["fields"][1]["tokens"], 1);
        assert_eq!(note["fields"][1]["docs_with"], 1);
        assert_eq!(note["fields"][2]["tokens"], 4);
        assert_eq!(note["fields"][2]["docs_with"], 2);
        // 필드별 항목: title (가 a b)+(나)+(다) = 5, heading (둘) = 1, body (본문 a)+(c) = 3.
        assert_eq!(note["fields"][0]["entries"], 5);
        assert_eq!(note["fields"][1]["entries"], 1);
        assert_eq!(note["fields"][2]["entries"], 3);
        assert_eq!(note["postings"], 8);
        assert_eq!(note["field_block_entries"], 6);
        let first = &arm["layouts"][1];
        assert_eq!(first["fields"][0]["tokens"], 4);
        // first-line: 본문 밖은 첫 줄 단어뿐 — (가, a), (나), (다).
        assert_eq!(first["field_block_entries"], 4);
        assert_eq!(first["postings"], 8);
        assert_eq!(arm["long"][0]["docs"], 0);
    }

    #[test]
    fn same_sequence_catches_a_shifted_position() {
        let ws = Analyzer::new(Arm::Ws).unwrap();
        let text = "a b\n# c\nd";
        let whole = ws.tokens(text).unwrap();
        let mut fields = Layout::Note.tokens(&ws, text).unwrap();
        assert!(same_sequence(&fields, &whole));
        fields.fields[2][0].position += 1;
        assert!(!same_sequence(&fields, &whole));
    }
}
