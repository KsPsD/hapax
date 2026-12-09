//! 판정 풀과 판정 묶음(비공개 평가용).
//!
//! 풀은 질의마다 다음을 합친 집합이다.
//! - run 들의 상위 `depth` 개.
//! - 추가 문서. 예를 들어 에이전트가 검색한 뒤 실제로 연 노트다.
//!
//! 정렬된 집합을 (시드, qid) 로 섞어 내므로 판정자는 어느 시스템이 무엇을 냈는지 모른다.
//! 섞인 순서는 run 을 준 순서와 무관하다.
//! 묶음은 질의마다 Markdown 한 파일이다. 질의, 정보 요구 설명, 풀 문서(docid·경로·본문)를 담는다.
//! 본문은 [`render`] 가 정한다: 길지 않으면 전부, 아주 길면 앞부분과 뒤쪽 발췌.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use hapax_eval::stats::{FNV_OFFSET, SplitMix64, fnv1a64};
use hapax_eval::trec::Run;
use serde::Serialize;

/// `qid\t값` 줄을 읽는다. 빈 줄과 `#` 로 시작하는 줄은 건너뛴다. 같은 qid 가 여러 번 나와도 된다
/// (추가 문서처럼 질의 하나에 여러 줄인 자료). 질의·정보 요구처럼 qid 마다 한 줄이어야 하면 [`read_unique_pairs`].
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

/// [`read_pairs`] 와 같되 qid 가 겹치면 오류다.
pub fn read_unique_pairs(path: &Path) -> Result<Vec<(String, String)>> {
    let pairs = read_pairs(path)?;
    let mut seen = BTreeSet::new();
    for (qid, _) in &pairs {
        if !seen.insert(qid.as_str()) {
            bail!("{} 에 qid {qid} 가 두 번 있다", path.display());
        }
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

/// 긴 문서 뒤쪽 발췌 하나의 앞뒤 폭(문자).
pub const EXCERPT_RADIUS: usize = 400;
/// 긴 문서 뒤쪽 발췌의 최대 수.
pub const MAX_EXCERPTS: usize = 3;

/// 긴 문서 뒤쪽에서 발췌할 자리를 고르는 규칙.
///
/// - `v1`: 질의 낱말이 나오는 곳을 문서 순서로 앞에서부터 고른다. 파일럿 공식 묶음(Opus 공식 판정이 본 것)을
///   만든 규칙이라, 그 묶음을 바이트 그대로 다시 만들 수 있게 남긴다. 흔한 낱말이 앞에 몰려 있으면 자리를 다 차지한다.
/// - `v2`: 낱말마다 첫 자리를 먼저 고르고(질의 낱말 순서대로), 남은 자리를 문서 순서로 채운다(결정 011 의 3).
///   문구도 약하게 고쳤다 — 찾는 것은 어절 원문 조각이라 "질의 낱말이 없다"고 단정할 수 없다.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Excerpt {
    V1,
    V2,
}

impl Excerpt {
    /// `pool.json` 과 판정 조건에 적는 이름. `pool.json` 에 이 칸이 없으면 `v1` 이다(v2 전의 묶음).
    pub fn label(self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V2 => "v2",
        }
    }
}

fn fold_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// 판정자에게 보일 본문.
///
/// - `max_chars` 자 이하면 전부 보인다.
/// - 더 길면 앞 `max_chars` 자에 더해, 그 뒤에서 질의 낱말이 나오는 곳 최대 [`MAX_EXCERPTS`] 군데를 앞뒤
///   [`EXCERPT_RADIUS`] 자씩 보인다. 어느 자리를 고르는지는 `rule`([`Excerpt`])이 정한다. 이미 고른 발췌와
///   겹치는 자리는 건너뛴다. 보이는 순서는 문서 순서다.
/// - 질의 낱말은 질의를 공백으로 나눈 2자 이상 조각이고, 소문자로 맞춘 부분 문자열로 찾는다. 어느 분석기(ws·M)
///   에도 기울지 않게 원문 조각을 쓴다.
///
/// 판정자가 앞부분만 보면, 뒤쪽에서야 요구에 답하는 긴 노트가 0 을 받는다(PR #4 리뷰: 앞 6000자 자르기로
/// 미리 정한 답 후보가 0 을 받고 질의가 평가에서 빠졌다).
pub fn render(text: &str, query: &str, max_chars: usize, rule: Excerpt) -> String {
    let chars: Vec<char> = text.chars().collect();
    let total = chars.len();
    if total <= max_chars {
        return text.to_owned();
    }
    let folded: Vec<char> = chars.iter().map(|c| fold_char(*c)).collect();
    let words: Vec<Vec<char>> = query
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|word| word.chars().count() >= 2)
        .map(|word| word.chars().map(fold_char).collect())
        .collect();
    // 낱말마다 앞 발췌 뒤에서 나오는 자리(문서 순서).
    let positions: Vec<Vec<usize>> = words
        .iter()
        .map(|word| {
            let mut found = Vec::new();
            let mut at = max_chars;
            while at + word.len() <= total {
                if folded[at..at + word.len()] == word[..] {
                    found.push(at);
                    at += word.len();
                } else {
                    at += 1;
                }
            }
            found
        })
        .collect();
    let window = |at: usize| {
        (
            at.saturating_sub(EXCERPT_RADIUS).max(max_chars),
            (at + EXCERPT_RADIUS).min(total),
        )
    };
    let mut hits: Vec<usize> = positions.iter().flatten().copied().collect();
    hits.sort_unstable();
    let windows = match rule {
        Excerpt::V1 => {
            let mut windows: Vec<(usize, usize)> = Vec::new();
            for at in hits {
                let (start, end) = window(at);
                if windows.last().is_some_and(|last| start < last.1) {
                    continue;
                }
                if windows.len() == MAX_EXCERPTS {
                    break;
                }
                windows.push((start, end));
            }
            windows
        }
        Excerpt::V2 => {
            // v1 은 문서 순서로 고르므로 바로 앞 발췌와만 견주면 됐다. 여기서는 순서가 섞이므로 고른 것 모두와 견준다.
            let mut windows: Vec<(usize, usize)> = Vec::new();
            let firsts = positions.iter().filter_map(|found| found.first().copied());
            for at in firsts.chain(hits) {
                if windows.len() == MAX_EXCERPTS {
                    break;
                }
                let (start, end) = window(at);
                if windows.iter().any(|&(s, e)| start < e && s < end) {
                    continue;
                }
                windows.push((start, end));
            }
            windows.sort_unstable();
            windows
        }
    };
    let (none, some) = match rule {
        Excerpt::V1 => ("그 뒤에는 질의 낱말이 없다", "질의 낱말이 나오는 곳"),
        Excerpt::V2 => (
            "그 뒤에서 질의 어절이 그대로 나오는 곳은 찾지 못했다",
            "질의 어절이 그대로 나오는 곳",
        ),
    };
    let mut out: String = chars[..max_chars].iter().collect();
    if windows.is_empty() {
        out.push_str(&format!(
            "\n\n(앞 {max_chars}자만 보였다 · 전체 {total}자 · {none})"
        ));
    } else {
        out.push_str(&format!(
            "\n\n(앞 {max_chars}자만 보였다 · 전체 {total}자 · 아래는 그 뒤에서 {some} {}군데의 발췌다)",
            windows.len()
        ));
        for (start, end) in windows {
            let piece: String = chars[start..end].iter().collect();
            out.push_str(&format!("\n\n[… {start}자째부터 …]\n{piece}"));
        }
    }
    out
}

/// `out_dir` 에 `pool.tsv`(qid\tdocid, 섞인 순서)와 질의별 `<qid>.md` 를 쓴다. 긴 본문은 `rule` 로 발췌한다.
pub fn write(
    out_dir: &Path,
    pool: &BTreeMap<String, Vec<String>>,
    topics: &[(String, String)],
    needs: &HashMap<String, String>,
    docs: &HashMap<String, Doc<'_>>,
    max_chars: usize,
    rule: Excerpt,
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
        writeln!(page, "문서 {}개.\n", list.len())?;
        for docid in list {
            writeln!(table, "{qid}\t{docid}")?;
            let doc = docs
                .get(docid)
                .with_context(|| format!("풀 문서 {docid} 가 말뭉치에 없다"))?;
            writeln!(page, "---\n\n## {docid}\n\n경로: {}\n", doc.path)?;
            writeln!(page, "{}\n", render(doc.text, query, max_chars, rule))?;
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

    #[test]
    fn short_documents_are_shown_whole() {
        for rule in [Excerpt::V1, Excerpt::V2] {
            assert_eq!(render("짧은 본문", "본문", 10, rule), "짧은 본문");
        }
    }

    #[test]
    fn long_documents_show_head_and_excerpts_after_it() {
        // 앞 10자 뒤에, 대소문자가 다른 질의 낱말이 멀리 떨어져 네 번 나온다.
        let gap = "가".repeat(1000);
        let text =
            format!("머리말머리말머리말머{gap}Notion 설정{gap}notion{gap}NOTION{gap}notion 끝");
        let shown = render(&text, "notion 설정 x", 10, Excerpt::V1);
        assert!(shown.starts_with("머리말머리말머리말머\n\n(앞 10자만 보였다"));
        assert!(shown.contains("3군데의 발췌"), "발췌는 최대 3군데다");
        assert_eq!(shown.matches("[… ").count(), 3);
        assert!(shown.contains("Notion 설정"));
        assert!(!shown.contains("notion 끝"), "넷째 자리는 보이지 않는다");
        // 한 자 낱말("x")은 찾지 않고, 겹치는 자리는 한 발췌로 친다("Notion"과 "설정"이 붙어 있다).
        let close = format!("{}{}", "가".repeat(20), "Notion 설정 notion");
        let shown = render(&close, "notion 설정", 10, Excerpt::V1);
        assert_eq!(shown.matches("[… ").count(), 1);
        // 뒤에 질의 낱말이 없으면 그렇게 적는다.
        assert!(
            render(&"나".repeat(30), "없는말", 10, Excerpt::V1)
                .contains("그 뒤에는 질의 낱말이 없다")
        );
    }

    #[test]
    fn v2_shows_the_first_place_of_each_word_before_filling_in_document_order() {
        // 흔한 낱말("노트")이 앞에 다섯 번, 드문 낱말("암호화")이 맨 뒤에 한 번 나온다.
        let gap = "가".repeat(1000);
        let text = format!(
            "머리말머리말머리말머{gap}노트 하나{gap}노트 둘{gap}노트 셋{gap}노트 넷{gap}노트 다섯{gap}암호화 끝"
        );
        let query = "노트 암호화";
        let v1 = render(&text, query, 10, Excerpt::V1);
        assert_eq!(v1.matches("[… ").count(), 3);
        assert!(
            !v1.contains("암호화"),
            "v1 은 흔한 낱말이 세 자리를 다 차지한다"
        );
        let v2 = render(&text, query, 10, Excerpt::V2);
        assert_eq!(v2.matches("[… ").count(), 3);
        assert!(
            v2.contains("암호화 끝"),
            "v2 는 드문 낱말의 첫 자리를 보인다"
        );
        // 낱말마다 첫 자리(노트 하나·암호화) 다음 남은 한 자리는 문서 순서(노트 둘)로 채우고, 보이는 순서는 문서 순서다.
        let at = |needle: &str| v2.find(needle).unwrap();
        assert!(at("노트 하나") < at("노트 둘") && at("노트 둘") < at("암호화 끝"));
        assert!(!v2.contains("노트 셋"));
        assert!(v2.contains("아래는 그 뒤에서 질의 어절이 그대로 나오는 곳 3군데의 발췌다"));
        // 겹침 규칙은 v1 과 같다: 이미 고른 발췌와 겹치는 자리는 건너뛴다.
        let close = format!("{}{}", "가".repeat(20), "Notion 설정 notion");
        assert_eq!(
            render(&close, "notion 설정", 10, Excerpt::V2)
                .matches("[… ")
                .count(),
            1
        );
        // 못 찾으면 단정하지 않는다.
        let none = render(&"나".repeat(30), "없는말", 10, Excerpt::V2);
        assert!(none.contains("그 뒤에서 질의 어절이 그대로 나오는 곳은 찾지 못했다"));
        assert!(!none.contains("질의 낱말이 없다"));
    }

    #[test]
    fn v2_matches_v1_when_every_word_is_already_shown() {
        // 낱말마다 첫 자리가 문서 순서 앞 세 자리 안에 있으면 두 규칙의 발췌 자리는 같다(문구만 다르다).
        let gap = "가".repeat(1000);
        let text =
            format!("머리말머리말머리말머{gap}Notion 설정{gap}notion{gap}NOTION{gap}notion 끝");
        let v1 = render(&text, "notion 설정", 10, Excerpt::V1);
        let v2 = render(&text, "notion 설정", 10, Excerpt::V2);
        assert_eq!(
            v1.replace("질의 낱말이 나오는 곳", "질의 어절이 그대로 나오는 곳"),
            v2
        );
        assert_eq!(Excerpt::V1.label(), "v1");
        assert_eq!(Excerpt::V2.label(), "v2");
    }

    #[test]
    fn unique_pairs_reject_repeated_qids() {
        let dir = std::env::temp_dir().join(format!("hapax-pairs-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.tsv");
        fs::write(&path, "q1\ta\nq2\tb\nq1\tc\n").unwrap();
        assert_eq!(read_pairs(&path).unwrap().len(), 3);
        assert!(read_unique_pairs(&path).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
