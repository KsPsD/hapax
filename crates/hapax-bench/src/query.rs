//! 노트 색인 검색 결과를 읽는 글로 낸다 — `notes-query` 와 에이전트 A/B 의 `vault-search`.
//!
//! 한 hit 는 순위·상대 경로·점수 한 줄과, 질의 단어가 든 본문 줄 최대 2개(줄 번호는 `notes-export` 로
//! 내보낸 파일 기준, 120자)다. 줄은 맞은 질의 단어 종류가 많은 것부터 고르고 줄 번호 순으로 보인다.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use anyhow::{Result, ensure};

use crate::baseline::{Arm, Hits, LineAnalyzer, Morph};
use crate::notes::{self, Snapshot};

/// `-k` 의 상한. 에이전트가 한 번에 너무 긴 출력을 받지 않게 한다.
pub const MAX_K: usize = 50;
const LINE_CHARS: usize = 120;
const LINES_PER_HIT: usize = 2;
/// 긴 줄에서 첫 맞은 단어 앞에 남길 글자 수.
const LEAD_CHARS: usize = 20;

/// 에이전트 A/B 가 이 실행 파일을 링크하는 이름. 이 이름으로 실행되면 `vault-search` 로 동작한다.
pub const VAULT_SEARCH: &str = "vault-search";

/// 검색 결과를 글로 낸다. `terms` 는 질의를 분석한 단어다.
pub fn render(
    snapshot: &Snapshot,
    hits: &Hits,
    terms: &[String],
    arm: Arm,
    morph: Option<&Morph>,
) -> Result<String> {
    if terms.is_empty() {
        return Ok("검색어에서 찾을 단어가 없다.\n".to_owned());
    }
    if hits.is_empty() {
        return Ok("맞는 노트가 없다.\n".to_owned());
    }
    let index: HashMap<&str, usize> = snapshot
        .paths
        .iter()
        .enumerate()
        .map(|(i, (docid, _))| (docid.as_str(), i))
        .collect();
    let wanted: BTreeSet<&str> = terms.iter().map(String::as_str).collect();
    let mut analyzer = LineAnalyzer::new(arm, morph)?;
    let mut out = String::new();
    for (rank, (docid, score)) in hits.iter().enumerate() {
        let &i = index
            .get(docid.as_str())
            .ok_or_else(|| anyhow::anyhow!("색인의 문서 {docid} 가 사본에 없다"))?;
        let relative = &snapshot.paths[i].1;
        writeln!(out, "{}. {relative} (점수 {score:.2})", rank + 1)?;
        let text = notes::file_text(relative, &snapshot.passages[i].text);
        let lines = matching_lines(&mut analyzer, text, &wanted)?;
        if lines.is_empty() {
            writeln!(
                out,
                "   (본문에는 질의 단어가 든 줄이 없다 — 파일 이름에서 맞았다)"
            )?;
        }
        for (line_no, snippet) in lines {
            writeln!(out, "   {line_no}: {snippet}")?;
        }
    }
    Ok(out)
}

/// 질의 단어가 든 줄 최대 [`LINES_PER_HIT`] 개를 (줄 번호, 발췌)로 낸다.
fn matching_lines(
    analyzer: &mut LineAnalyzer<'_>,
    text: &str,
    wanted: &BTreeSet<&str>,
) -> Result<Vec<(usize, String)>> {
    // (맞은 단어 종류 수, 줄 번호, 첫 맞은 위치)
    let mut candidates: Vec<(usize, usize, usize)> = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let mut matched = BTreeSet::new();
        let mut first = None;
        for (term, offset) in analyzer.tokens(line)? {
            if wanted.contains(term.as_str()) {
                matched.insert(term);
                first.get_or_insert(offset);
            }
        }
        if let Some(first) = first {
            candidates.push((matched.len(), index + 1, first));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    candidates.truncate(LINES_PER_HIT);
    candidates.sort_by_key(|c| c.1);
    Ok(candidates
        .into_iter()
        .map(|(_, line_no, offset)| (line_no, snippet(lines[line_no - 1], offset)))
        .collect())
}

/// 줄을 [`LINE_CHARS`] 자 안으로 자른다. 길면 첫 맞은 단어(바이트 위치 `offset`) 앞 [`LEAD_CHARS`] 자부터 보이고,
/// 잘린 쪽에 `…` 을 붙인다. 탭은 공백으로 바꾼다.
fn snippet(line: &str, offset: usize) -> String {
    let chars: Vec<char> = line
        .trim_end()
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect();
    if chars.len() <= LINE_CHARS {
        return chars.into_iter().collect();
    }
    let at = line
        .get(..offset.min(line.len()))
        .map_or(0, |head| head.chars().count());
    let start = at.saturating_sub(LEAD_CHARS).min(chars.len() - LINE_CHARS);
    let end = start + LINE_CHARS;
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&chars[start..end]);
    if end < chars.len() {
        out.push('…');
    }
    out
}

/// `vault-search` 의 인자. 에이전트가 `--help` 로 보는 글이라 짧게 둔다.
#[derive(clap::Parser)]
#[command(
    name = "vault-search",
    about = "이 노트 폴더를 검색해 맞는 노트를 점수 순으로 보여 준다"
)]
struct VaultSearch {
    /// 검색어(여러 낱말을 그대로 이어 써도 된다)
    #[arg(required = true)]
    query: Vec<String>,
    /// 보여 줄 노트 수(1–50)
    #[arg(short, default_value_t = 10)]
    k: usize,
}

/// 이 실행 파일이 `vault-search` 라는 이름으로 불렸는가.
pub fn invoked_as_vault_search() -> bool {
    std::env::args_os()
        .next()
        .and_then(|arg0| {
            std::path::Path::new(&arg0)
                .file_name()
                .map(|name| name == VAULT_SEARCH)
        })
        .unwrap_or(false)
}

/// `vault-search` 의 설정. `ab-run` 이 B 조건의 환경에 넣는다.
pub struct VaultSearchEnv {
    /// 말뭉치 설정 파일(`HAPAX_VAULT_CORPUS`).
    pub corpus: std::path::PathBuf,
    /// 팔(`HAPAX_VAULT_ARM`, 기본 ws).
    pub arm: Arm,
    /// 기대하는 사본 지문(`HAPAX_VAULT_SNAPSHOT`). 있으면 지금 사본과 다를 때 검색하지 않는다.
    pub snapshot: Option<String>,
}

pub fn vault_search_env() -> Result<VaultSearchEnv> {
    let corpus = std::env::var_os("HAPAX_VAULT_CORPUS")
        .ok_or_else(|| anyhow::anyhow!("HAPAX_VAULT_CORPUS 가 없다 — 검색할 말뭉치를 모른다"))?;
    let arm = match std::env::var("HAPAX_VAULT_ARM").as_deref() {
        Err(_) | Ok("ws") => Arm::Ws,
        Ok("m") => Arm::M,
        Ok(other) => anyhow::bail!("HAPAX_VAULT_ARM {other:?} 는 ws 나 m 이어야 한다"),
    };
    Ok(VaultSearchEnv {
        corpus: corpus.into(),
        arm,
        snapshot: std::env::var("HAPAX_VAULT_SNAPSHOT").ok(),
    })
}

/// `vault-search` 의 인자를 읽는다(`k` 범위 확인 포함). 질의는 낱말을 공백으로 잇는다.
pub fn vault_search_args() -> Result<(String, usize)> {
    use clap::Parser as _;
    let args = VaultSearch::parse();
    ensure!((1..=MAX_K).contains(&args.k), "-k 는 1 이상 {MAX_K} 이하다");
    Ok((args.query.join(" "), args.k))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::miracl::Passage;

    fn snapshot(docs: &[(&str, &str)]) -> Snapshot {
        Snapshot {
            passages: docs
                .iter()
                .map(|(path, text)| Passage {
                    docid: notes::docid(path),
                    text: (*text).to_owned(),
                })
                .collect(),
            paths: docs
                .iter()
                .map(|(path, _)| (notes::docid(path), (*path).to_owned()))
                .collect(),
            fingerprint: String::new(),
        }
    }

    #[test]
    fn renders_ranked_hits_with_matching_lines() {
        let snap = snapshot(&[
            (
                "a/rust.md",
                "rust\n머리말\nRust 와 BM25 이야기\n상관없는 줄\nbm25 만\n다시 rust bm25",
            ),
            ("b/title-only.md", "title-only\n본문엔 없다"),
        ]);
        let hits = vec![
            (notes::docid("a/rust.md"), 3.456),
            (notes::docid("b/title-only.md"), 1.0),
        ];
        let terms = vec!["rust".to_owned(), "bm25".to_owned()];
        let text = render(&snap, &hits, &terms, Arm::Ws, None).unwrap();
        // 제목 줄을 뗀 본문 기준 줄 번호: 2행·5행이 두 단어를 다 갖고, 4행은 하나라 빠진다.
        assert_eq!(
            text,
            "1. a/rust.md (점수 3.46)\n   2: Rust 와 BM25 이야기\n   5: 다시 rust bm25\n\
             2. b/title-only.md (점수 1.00)\n   (본문에는 질의 단어가 든 줄이 없다 — 파일 이름에서 맞았다)\n"
        );
        assert_eq!(
            render(&snap, &Vec::new(), &terms, Arm::Ws, None).unwrap(),
            "맞는 노트가 없다.\n"
        );
        assert_eq!(
            render(&snap, &hits, &[], Arm::Ws, None).unwrap(),
            "검색어에서 찾을 단어가 없다.\n"
        );
    }

    #[test]
    fn long_lines_are_cut_around_the_first_match() {
        let line = format!("{}검색 대상{}", "가".repeat(200), "나".repeat(200));
        let offset = line.find("검색").unwrap();
        let cut = snippet(&line, offset);
        assert_eq!(cut.chars().count(), LINE_CHARS + 2);
        assert!(cut.starts_with('…') && cut.ends_with('…'));
        assert!(cut.contains("검색 대상"));
        assert_eq!(cut.chars().nth(1 + LEAD_CHARS), Some('검'));
        // 맞은 곳이 끝 가까이면 끝에 붙인다.
        let tail = format!("{}끝", "가".repeat(300));
        let cut = snippet(&tail, tail.find('끝').unwrap());
        assert!(cut.starts_with('…') && cut.ends_with('끝'));
        assert_eq!(snippet("짧은\t줄  ", 0), "짧은 줄");
    }
}
