//! 검색 요청 한 번: 질의 검사 → 신선도 확인·재색인 → 검색 → 응답. `hapax search` 와 `hapax mcp` 가 같이 부른다.
//! 안내(재색인·touch·stale)는 stderr 에 쓰고 stdout 은 건드리지 않는다.

use anyhow::Result;
use hapax_core::analysis::Analyzer;
use hapax_core::corpus::Filter;
use hapax_core::search::Bm25;

use crate::output::Response;
use crate::paths::Corpus;
use crate::query;
use crate::store::{self, ArmOrigin, BuildReport, Refresh, RefreshKind};
use crate::timing::Timings;

#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub k: usize,
    pub params: Bm25,
    pub refresh: Refresh,
    /// arm 을 어떻게 받았나(`never` 오류의 안내 문구).
    pub origin: ArmOrigin,
    pub threads: usize,
    pub explain: bool,
}

pub struct Outcome {
    pub response: Response,
    /// 이번 호출에서 재색인했으면 그 보고서.
    pub report: Option<BuildReport>,
}

/// `analysis` 는 `analyzer` 의 fingerprint(16진수)다.
pub fn search(
    corpus: &Corpus,
    analyzer: &Analyzer,
    analysis: &str,
    query: &str,
    options: Options,
    timings: &mut Timings,
) -> Result<Outcome> {
    let Options {
        k,
        params,
        refresh,
        origin,
        threads,
        explain,
    } = options;
    let arm = analyzer.arm();
    // 잘못된 질의가 재색인을 일으키지 않게 신선도 확인보다 먼저 검사한다.
    query::terms(analyzer, query)?;
    let prepared = store::prepare(
        corpus, analyzer, analysis, refresh, origin, threads, timings,
    )?;
    if let Some((before, report)) = &prepared.refreshed {
        let how = match report.refresh_kind {
            RefreshKind::Merge => format!("병합, 분석 {}", report.analyzed),
            _ => "전체".to_owned(),
        };
        note!(
            "hapax: {} {} 색인을 다시 만들었다({}) — {how} · 문서 {} · {:.0} ms",
            corpus.name,
            arm.name(),
            before.describe(),
            report.docs,
            report.total_ms
        );
    }
    if let Some(n) = prepared.touched {
        note!(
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
        analyzer,
        query::Request {
            query,
            k,
            params,
            explain,
        },
        timings,
    )?;
    if found.stale_same_stat > 0 {
        note!(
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
        k1: params.k1,
        b: params.b,
        query: query.to_owned(),
        refreshed: prepared.refreshed.is_some(),
        refresh_kind: prepared.refresh_kind,
        index_stale: prepared.stale,
        took_ms: timings.elapsed_ms(),
        truncated: false,
        explain_dropped: false,
        filtered: found.filtered,
        hits: found.hits,
    };
    Ok(Outcome {
        response,
        report: prepared.refreshed.map(|(_, report)| report),
    })
}
