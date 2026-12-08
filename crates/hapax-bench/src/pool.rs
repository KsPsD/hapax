//! 판정 풀과 판정 묶음(비공개 평가용).
//!
//! 풀은 질의마다 다음을 합친 집합이다.
//! - run 들의 상위 `depth` 개.
//! - 추가 문서. 예를 들어 에이전트가 검색한 뒤 실제로 연 노트다.
//!
//! 정렬된 집합을 (시드, qid) 로 섞어 내므로 판정자는 어느 시스템이 무엇을 냈는지 모른다.
//! 섞인 순서는 run 을 준 순서와 무관하다.
//! 묶음은 질의마다 Markdown 한 파일이다. 질의, 정보 요구 설명, 풀 문서(docid·경로·앞부분 본문)를 담는다.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use hapax_eval::stats::{FNV_OFFSET, SplitMix64, fnv1a64};
use hapax_eval::trec::Run;
use serde::Serialize;

/// `qid\t값` 줄을 읽는다. 빈 줄과 `#` 로 시작하는 줄은 건너뛴다. qid 가 겹치면 오류다.
pub fn read_pairs(path: &Path) -> Result<Vec<(String, String)>> {
    let text =
        fs::read_to_string(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('\t') else {
            bail!(
                "{} {}행: 탭으로 나뉜 두 칸이 아니다",
                path.display(),
                index + 1
            );
        };
        let key = key.trim();
        if key.is_empty() || key.chars().any(char::is_whitespace) {
            bail!(
                "{} {}행: 첫 칸이 비었거나 공백을 담고 있다",
                path.display(),
                index + 1
            );
        }
        pairs.push((key.to_owned(), value.trim().to_owned()));
    }
    Ok(pairs)
}

#[derive(Debug, Default, Serialize)]
pub struct PoolStats {
    pub queries: usize,
    /// 풀 전체 (질의, 문서) 쌍 수.
    pub pairs: usize,
    pub max_per_query: usize,
    /// 추가 문서 가운데 run 상위에 없어서 새로 들어간 것.
    pub extra_added: usize,
}

fn query_seed(seed: u64, qid: &str) -> u64 {
    fnv1a64(fnv1a64(FNV_OFFSET, &seed.to_le_bytes()), qid.as_bytes())
}

/// 질의 → 섞인 docid 목록. `extra` 는 (qid, docid) 이다.
pub fn build(
    runs: &[Run],
    qids: &[String],
    depth: usize,
    extra: &[(String, String)],
    seed: u64,
) -> (BTreeMap<String, Vec<String>>, PoolStats) {
    let mut stats = PoolStats::default();
    let mut pool = BTreeMap::new();
    for qid in qids {
        let mut docs: BTreeSet<String> = runs
            .iter()
            .flat_map(|run| run.ranking(qid).iter().take(depth).cloned())
            .collect();
        for (_, docid) in extra.iter().filter(|(q, _)| q == qid) {
            if docs.insert(docid.clone()) {
                stats.extra_added += 1;
            }
        }
        let mut docs: Vec<String> = docs.into_iter().collect();
        let mut rng = SplitMix64::new(query_seed(seed, qid));
        for i in (1..docs.len()).rev() {
            let j = rng.below(i as u64 + 1) as usize;
            docs.swap(i, j);
        }
        stats.pairs += docs.len();
        stats.max_per_query = stats.max_per_query.max(docs.len());
        pool.insert(qid.clone(), docs);
    }
    stats.queries = pool.len();
    (pool, stats)
}

/// 문서 하나의 판정용 정보.
pub struct Doc<'a> {
    pub path: &'a str,
    pub text: &'a str,
}

/// `out_dir` 에 `pool.tsv`(qid\tdocid, 섞인 순서)와 질의별 `<qid>.md` 를 쓴다.
pub fn write(
    out_dir: &Path,
    pool: &BTreeMap<String, Vec<String>>,
    topics: &[(String, String)],
    needs: &HashMap<String, String>,
    docs: &HashMap<String, Doc<'_>>,
    max_chars: usize,
) -> Result<()> {
    fs::create_dir_all(out_dir)?;
    let mut table = String::new();
    for (qid, query) in topics {
        let Some(list) = pool.get(qid) else { continue };
        let mut page = String::new();
        writeln!(page, "# {qid}\n")?;
        writeln!(page, "질의: {query}\n")?;
        writeln!(
            page,
            "정보 요구: {}\n",
            needs.get(qid).map_or("(설명 없음)", String::as_str)
        )?;
        writeln!(
            page,
            "문서 {}개. 문서마다 `{qid} 0 <docid> <등급>` 한 줄을 `{qid}.qrels` 에 쓴다(0 관련 없음 · 1 일부 관련 · 2 핵심).\n",
            list.len()
        )?;
        for docid in list {
            writeln!(table, "{qid}\t{docid}")?;
            let doc = docs
                .get(docid)
                .with_context(|| format!("풀 문서 {docid} 가 말뭉치에 없다"))?;
            let total = doc.text.chars().count();
            let shown: String = doc.text.chars().take(max_chars).collect();
            writeln!(page, "---\n\n## {docid}\n\n경로: {}\n", doc.path)?;
            writeln!(page, "{shown}\n")?;
            if total > max_chars {
                writeln!(page, "(앞 {max_chars}자만 보였다 · 전체 {total}자)\n")?;
            }
        }
        fs::write(out_dir.join(format!("{qid}.md")), page)?;
    }
    fs::write(out_dir.join("pool.tsv"), table)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(text: &str) -> Run {
        Run::parse(text.as_bytes()).unwrap()
    }

    #[test]
    fn pool_is_union_of_tops_plus_extra_and_independent_of_run_order() {
        let a = run("q Q0 a1 1 3 t\nq Q0 a2 2 2 t\nq Q0 a3 3 1 t\n");
        let b = run("q Q0 b1 1 3 t\nq Q0 a1 2 2 t\n");
        let qids = vec!["q".to_owned()];
        let extra = vec![
            ("q".to_owned(), "x".to_owned()),
            ("q".to_owned(), "a2".to_owned()),
        ];
        let (ab, stats) = build(&[a.clone(), b.clone()], &qids, 2, &extra, 7);
        let (ba, _) = build(&[b, a], &qids, 2, &extra, 7);
        assert_eq!(ab, ba);
        let mut set = ab["q"].clone();
        set.sort();
        assert_eq!(set, ["a1", "a2", "b1", "x"]);
        assert_eq!((stats.pairs, stats.extra_added), (4, 1));
    }
}
