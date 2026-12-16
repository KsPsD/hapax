//! TREC 형식 정답(qrels)과 실행 결과(run).
//!
//! qrels 한 줄은 `qid iter docid grade` 다. grade > 0 이면 정답이고, 이득(gain)은 grade 를 그대로 쓴다.
//! run 한 줄은 `qid Q0 docid rank score tag` 여섯 필드다. 질의 안의 순서는 rank 오름차순이고,
//! rank 가 같으면 파일 순서다.
//!
//! trec_eval 은 rank 를 버리고 score 로 다시 정렬하며 동점은 docid 역순으로 푼다.
//! hapax 는 시스템이 낸 순서를 그대로 평가한다 — 동점을 어떻게 푸는지도 순위의 일부다.
//! 그래서 rank 순서와 score 순서가 어긋나거나 rank 가 겹치는 질의는 세어서 알린다.
//!
//! 파일 첫 줄의 UTF-8 BOM 은 벗긴다(첫 qid 가 다른 질의로 갈라지는 것을 막는다).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::stats::{FNV_OFFSET, fnv1a64};

/// 한 질의의 판정: docid → 등급.
pub type Judgments = HashMap<String, i32>;

/// 정답(등급 > 0) 문서 수.
pub fn num_relevant(judgments: &Judgments) -> usize {
    judgments.values().filter(|&&grade| grade > 0).count()
}

fn strip_bom(line: String, line_no: usize) -> String {
    match line.strip_prefix('\u{FEFF}') {
        Some(rest) if line_no == 1 => rest.to_owned(),
        _ => line,
    }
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
            let line = strip_bom(line, line_no);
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

    /// `keep(qid)` 가 참인 질의만 남긴다(다 읽은 뒤 거르므로 BOM·형식 검사는 파일 전체에 [`Qrels::parse`] 그대로다).
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.queries.retain(|qid, _| keep(qid));
    }

    pub fn is_empty(&self) -> bool {
        self.queries.is_empty()
    }

    /// 판정 내용(등급 0 포함)의 지문. 줄 순서·중복과 무관하다. 다른 qrels 로 만든 평가끼리
    /// 비교하는 것을 막는 데 쓴다(FNV-1a 64, 암호용 아님).
    ///
    /// 해시에 넣는 바이트열은 개수·길이를 앞에 붙인 정규 직렬화라, 판정 집합이 다르면 바이트열도 반드시 다르다
    /// (ID 에 어떤 바이트가 들어 있어도). 남는 충돌은 64비트 해시 자체의 확률적 충돌뿐이다.
    pub fn fingerprint(&self) -> u64 {
        fn length(hash: u64, len: usize) -> u64 {
            fnv1a64(hash, &(len as u64).to_le_bytes())
        }
        fn bytes(hash: u64, data: &[u8]) -> u64 {
            fnv1a64(length(hash, data.len()), data)
        }
        let mut hash = length(FNV_OFFSET, self.queries.len());
        for (qid, judgments) in &self.queries {
            hash = bytes(hash, qid.as_bytes());
            hash = length(hash, judgments.len());
            let mut pairs: Vec<(&String, &i32)> = judgments.iter().collect();
            pairs.sort_unstable();
            for (docid, grade) in pairs {
                hash = bytes(hash, docid.as_bytes());
                hash = fnv1a64(hash, &grade.to_le_bytes());
            }
        }
        hash
    }
}

/// run 을 읽으며 센 경고. 평가는 그대로 하되 사람에게 알린다.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RunWarnings {
    /// 같은 rank 가 두 번 이상 나온 질의 수(그 사이 순서는 파일 순서로 정했다).
    pub queries_with_tied_ranks: usize,
    /// rank 순서로 늘어놓았을 때 score 가 커지는 곳이 있는 질의 수.
    pub queries_with_score_inversions: usize,
    /// rank 는 다른데 이웃한 score 가 같은 곳이 있는 질의 수. trec_eval 은 이런 동점을 docid 로 다시 정렬하므로
    /// 두 평가기의 숫자가 갈릴 수 있는 곳이다.
    pub queries_with_score_ties: usize,
}

/// 질의별 순위 목록.
#[derive(Debug, Default, Clone)]
pub struct Run {
    rankings: BTreeMap<String, Vec<String>>,
    warnings: RunWarnings,
}

impl Run {
    /// 한 질의에 같은 docid 가 두 번 나오면 오류다(어느 쪽 순위로 셀지 정할 수 없다).
    /// 여섯 필드가 아닌 줄도 오류다 — tag 를 뺀 다섯 필드 줄과, tag 있는 줄의 공백 섞인 docid(일곱 토큰 이상)를 거부한다.
    /// 공백으로 나누는 형식이라 tag 없는 줄의 공백 docid 가 마침 여섯 토큰이 되는 경우는 원리상 가를 수 없다.
    pub fn parse(reader: impl BufRead) -> Result<Self> {
        let mut entries: BTreeMap<String, Vec<(u64, usize, f64, String)>> = BTreeMap::new();
        for (index, line) in reader.lines().enumerate() {
            let line_no = index + 1;
            let line = line.with_context(|| format!("run {line_no}행을 읽지 못했다"))?;
            let line = strip_bom(line, line_no);
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.is_empty() {
                continue;
            }
            let [qid, _q0, docid, rank, score, _tag] = fields[..] else {
                bail!(
                    "run {line_no}행: `qid Q0 docid rank score tag` 여섯 필드가 아니다: {line:?}"
                );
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
            entries.entry(qid.to_owned()).or_default().push((
                rank,
                line_no,
                score,
                docid.to_owned(),
            ));
        }
        let mut warnings = RunWarnings::default();
        let mut rankings = BTreeMap::new();
        for (qid, mut list) in entries {
            list.sort_unstable_by_key(|&(rank, line_no, _, _)| (rank, line_no));
            if list.windows(2).any(|w| w[0].0 == w[1].0) {
                warnings.queries_with_tied_ranks += 1;
            }
            if list.windows(2).any(|w| w[1].2 > w[0].2) {
                warnings.queries_with_score_inversions += 1;
            }
            if list
                .windows(2)
                .any(|w| w[0].0 != w[1].0 && w[1].2 == w[0].2)
            {
                warnings.queries_with_score_ties += 1;
            }
            rankings.insert(
                qid,
                list.into_iter().map(|(_, _, _, docid)| docid).collect(),
            );
        }
        let mut run = Self::from_rankings(rankings)?;
        run.warnings = warnings;
        Ok(run)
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
        Ok(Self {
            rankings,
            warnings: RunWarnings::default(),
        })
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

    pub fn warnings(&self) -> &RunWarnings {
        &self.warnings
    }
}

/// 한 질의의 결과를 TREC run 줄로 쓴다. rank 는 1부터 매긴다.
/// qid·docid·tag 가 비었거나 공백을 담으면 형식이 깨지므로 거부한다.
pub fn write_ranking<'a>(
    out: &mut impl Write,
    qid: &str,
    hits: impl IntoIterator<Item = (&'a str, f64)>,
    tag: &str,
) -> io::Result<()> {
    let malformed = |s: &str| s.is_empty() || s.chars().any(char::is_whitespace);
    if malformed(qid) || malformed(tag) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("qid {qid:?} 나 tag {tag:?} 가 비었거나 공백을 담고 있다"),
        ));
    }
    for (index, (docid, score)) in hits.into_iter().enumerate() {
        if malformed(docid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("docid {docid:?} 가 비었거나 공백을 담고 있다"),
            ));
        }
        writeln!(out, "{qid} Q0 {docid} {} {score} {tag}", index + 1)?;
    }
    Ok(())
}
