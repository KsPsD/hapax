//! TREC 형식 정답(qrels)과 실행 결과(run).
//!
//! qrels 한 줄은 `qid iter docid grade` 다. grade > 0 이면 정답이고, 이득(gain)은 grade 를 그대로 쓴다.
//! run 한 줄은 `qid Q0 docid rank score [tag]` 다. 질의 안의 순서는 rank 오름차순이고, rank 가 같으면 파일 순서다.
//!
//! trec_eval 은 rank 를 버리고 score 로 다시 정렬하며 동점은 docid 역순으로 푼다.
//! hapax 는 시스템이 낸 순서를 그대로 평가한다 — 동점을 어떻게 푸는지도 순위의 일부다.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

/// 한 질의의 판정: docid → 등급.
pub type Judgments = HashMap<String, i32>;

/// 정답(등급 > 0) 문서 수.
pub fn num_relevant(judgments: &Judgments) -> usize {
    judgments.values().filter(|&&grade| grade > 0).count()
}

/// 질의별 판정 모음. 질의는 qid 순으로 돈다.
#[derive(Debug, Default, Clone)]
pub struct Qrels {
    queries: BTreeMap<String, Judgments>,
}

impl Qrels {
    /// 같은 (qid, docid) 가 다른 등급으로 두 번 나오면 오류다. 같은 등급의 중복은 허용한다.
    pub fn parse(reader: impl BufRead) -> Result<Self> {
        let mut queries: BTreeMap<String, Judgments> = BTreeMap::new();
        for (index, line) in reader.lines().enumerate() {
            let line_no = index + 1;
            let line = line.with_context(|| format!("qrels {line_no}행을 읽지 못했다"))?;
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.is_empty() {
                continue;
            }
            let [qid, _iteration, docid, grade] = fields[..] else {
                bail!("qrels {line_no}행: `qid iter docid grade` 네 필드가 아니다: {line:?}");
            };
            let grade: i32 = grade
                .parse()
                .with_context(|| format!("qrels {line_no}행: 등급 {grade:?} 가 정수가 아니다"))?;
            let judgments = queries.entry(qid.to_owned()).or_default();
            if let Some(previous) = judgments.insert(docid.to_owned(), grade)
                && previous != grade
            {
                bail!(
                    "qrels {line_no}행: ({qid}, {docid}) 의 등급이 {previous} 과 {grade} 로 충돌한다"
                );
            }
        }
        Ok(Self { queries })
    }

    pub fn from_path(path: &Path) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("qrels {} 를 열지 못했다", path.display()))?;
        Self::parse(BufReader::new(file)).with_context(|| format!("qrels {}", path.display()))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Judgments)> {
        self.queries
            .iter()
            .map(|(qid, judgments)| (qid.as_str(), judgments))
    }

    pub fn get(&self, qid: &str) -> Option<&Judgments> {
        self.queries.get(qid)
    }

    pub fn contains(&self, qid: &str) -> bool {
        self.queries.contains_key(qid)
    }

    pub fn len(&self) -> usize {
        self.queries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queries.is_empty()
    }
}

/// 질의별 순위 목록.
#[derive(Debug, Default, Clone)]
pub struct Run {
    rankings: BTreeMap<String, Vec<String>>,
}

impl Run {
    /// 한 질의에 같은 docid 가 두 번 나오면 오류다(어느 쪽 순위로 셀지 정할 수 없다).
    pub fn parse(reader: impl BufRead) -> Result<Self> {
        let mut entries: BTreeMap<String, Vec<(u64, usize, String)>> = BTreeMap::new();
        for (index, line) in reader.lines().enumerate() {
            let line_no = index + 1;
            let line = line.with_context(|| format!("run {line_no}행을 읽지 못했다"))?;
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.is_empty() {
                continue;
            }
            let (qid, docid, rank, score) = match fields[..] {
                [qid, _q0, docid, rank, score] | [qid, _q0, docid, rank, score, _] => {
                    (qid, docid, rank, score)
                }
                _ => bail!(
                    "run {line_no}행: `qid Q0 docid rank score [tag]` 형식이 아니다: {line:?}"
                ),
            };
            let rank: u64 = rank.parse().with_context(|| {
                format!("run {line_no}행: rank {rank:?} 가 음이 아닌 정수가 아니다")
            })?;
            let score: f64 = score
                .parse()
                .with_context(|| format!("run {line_no}행: score {score:?} 가 수가 아니다"))?;
            if !score.is_finite() {
                bail!("run {line_no}행: score 가 유한한 수가 아니다: {score}");
            }
            entries
                .entry(qid.to_owned())
                .or_default()
                .push((rank, line_no, docid.to_owned()));
        }
        let rankings = entries
            .into_iter()
            .map(|(qid, mut list)| {
                list.sort_unstable_by_key(|&(rank, line_no, _)| (rank, line_no));
                (qid, list.into_iter().map(|(_, _, docid)| docid).collect())
            })
            .collect();
        Self::from_rankings(rankings)
    }

    pub fn from_path(path: &Path) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("run {} 를 열지 못했다", path.display()))?;
        Self::parse(BufReader::new(file)).with_context(|| format!("run {}", path.display()))
    }

    /// 이미 순서가 정해진 목록으로 만든다. 질의 안 docid 중복은 오류다.
    pub fn from_rankings(rankings: BTreeMap<String, Vec<String>>) -> Result<Self> {
        for (qid, docids) in &rankings {
            let mut seen = HashSet::with_capacity(docids.len());
            for docid in docids {
                if !seen.insert(docid.as_str()) {
                    bail!("run: 질의 {qid} 에 문서 {docid} 가 두 번 나온다");
                }
            }
        }
        Ok(Self { rankings })
    }

    /// 질의의 순위 목록. run 에 없는 질의면 빈 목록이다.
    pub fn ranking(&self, qid: &str) -> &[String] {
        self.rankings
            .get(qid)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    pub fn qids(&self) -> impl Iterator<Item = &str> {
        self.rankings.keys().map(String::as_str)
    }
}

/// 한 질의의 결과를 TREC run 줄로 쓴다. rank 는 1부터 매긴다.
/// qid·docid·tag 에 공백이 있으면 형식이 깨지므로 거부한다.
pub fn write_ranking<'a>(
    out: &mut impl Write,
    qid: &str,
    hits: impl IntoIterator<Item = (&'a str, f64)>,
    tag: &str,
) -> io::Result<()> {
    let has_space = |s: &str| s.is_empty() || s.chars().any(char::is_whitespace);
    if has_space(qid) || has_space(tag) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("qid {qid:?} 나 tag {tag:?} 가 비었거나 공백을 담고 있다"),
        ));
    }
    for (index, (docid, score)) in hits.into_iter().enumerate() {
        if has_space(docid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("docid {docid:?} 가 비었거나 공백을 담고 있다"),
            ));
        }
        writeln!(out, "{qid} Q0 {docid} {} {score} {tag}", index + 1)?;
    }
    Ok(())
}
