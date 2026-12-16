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
//! 묶음이 판정자 한 번에 주기 너무 길면 쌍을 묶음 순서대로 연속 조각으로 나눈다([`write`] 의 `max_packet_chars`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::ops::Range;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use hapax_eval::stats::{FNV_OFFSET, SplitMix64, fnv1a64};
use hapax_eval::trec::Run;
use serde::Serialize;
use sha2::Digest as _;

/// 바이트의 sha256(16진수 소문자).
pub fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", sha2::Sha256::digest(bytes))
}

/// `pool --like` 가 견주는 `pool.json` 칸. 하나라도 다르면 앞 묶음과 같은 조건의 묶음이 아니다
/// (셋째 판정 묶음이 처음 묶음과 다른 사본·정보 요구·발췌 규칙으로 만들어지는 실수를 막는다, PR #10 리뷰).
pub const LIKE_KEYS: [&str; 6] = [
    "snapshot",
    "seed",
    "max_chars",
    "excerpt",
    "topics_sha256",
    "needs_sha256",
];

/// `pool --like` 가 견주되, 한쪽에만 있으면 0 으로 보는 칸. 묶음 나누기 한도는 0(나누지 않음)이면 `pool.json` 에
/// 쓰지 않고, 그 칸이 생기기 전의 `pool` 은 나누지 않았다. 셋째 묶음은 처음 묶음과 같은 한도로 나눈다 — 나뉜
/// 판정과 안 나뉜 판정을 섞지 않는다.
pub const LIKE_KEYS_ZERO_IF_ABSENT: [&str; 1] = ["max_packet_chars"];

/// 앞 묶음의 `pool.json`(`first`)과 지금 묶음의 조건(`now`)에서 [`LIKE_KEYS`]·[`LIKE_KEYS_ZERO_IF_ABSENT`] 가운데
/// 다른 칸을 `칸: 앞 값 · 지금 값` 으로 돌려준다. 앞 묶음에 [`LIKE_KEYS`] 칸이 없으면(그 칸을 남기기 전의 `pool`)
/// 견줄 수 없어 오류다.
pub fn like_mismatches(first: &serde_json::Value, now: &serde_json::Value) -> Result<Vec<String>> {
    let mut mismatches = Vec::new();
    for key in LIKE_KEYS {
        let Some(had) = first.get(key) else {
            bail!(
                "앞 묶음의 pool.json 에 {key} 칸이 없다 — 그 칸을 남기기 전의 pool 이 만든 묶음이라 견줄 수 없다"
            );
        };
        let now = now.get(key).unwrap_or(&serde_json::Value::Null);
        if had != now {
            mismatches.push(format!("{key}: 앞 {had} · 지금 {now}"));
        }
    }
    let zero = serde_json::Value::from(0u64);
    for key in LIKE_KEYS_ZERO_IF_ABSENT {
        let had = first.get(key).unwrap_or(&zero);
        let now = now.get(key).unwrap_or(&zero);
        if had != now {
            mismatches.push(format!("{key}: 앞 {had} · 지금 {now}"));
        }
    }
    Ok(mismatches)
}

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
/// - `v2`: 앞부분에 보이지 않는 낱말마다 한 자리를 먼저 고르고(뒤쪽 출현이 적은 낱말부터), 남은 자리를 문서 순서로
///   채운다(결정 011 의 3, PR #10 리뷰). 고른 창에 걸친 낱말은 그 창을 늘려 담고, 맞닿은 창은 한 덩어리로 잇는다
///   (PR #10 재확인). 그래도 담지 못한 낱말은 머리말에 적는다. 문구도 약하게 고쳤다 — 찾는 것은
///   어절 원문 조각이라 "질의 낱말이 없다"고 단정할 수 없다. 자세한 것은 [`v2_windows`].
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

/// `word` 가 `folded[from..]` 에서 나오는 자리(문서 순서, 겹치지 않게 앞에서부터).
fn find(folded: &[char], word: &[char], from: usize) -> Vec<usize> {
    let mut found = Vec::new();
    let mut at = from;
    while at + word.len() <= folded.len() {
        if folded[at..at + word.len()] == word[..] {
            found.push(at);
            at += word.len();
        } else {
            at += 1;
        }
    }
    found
}

/// 판정자에게 보일 본문.
///
/// - `max_chars` 자 이하면 전부 보인다.
/// - 더 길면 앞 `max_chars` 자에 더해, 그 뒤에서 질의 낱말이 나오는 곳 최대 [`MAX_EXCERPTS`] 군데를 앞뒤
///   [`EXCERPT_RADIUS`] 자씩 보인다. 어느 자리를 고르는지는 `rule`([`Excerpt`])이 정한다. 발췌끼리는 겹치지
///   않는다. 보이는 순서는 문서 순서다.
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
    // 원문 조각(머리말에 적는다)과, 소문자로 맞춘 조각(찾는 데 쓴다). `fold_char` 는 글자 하나를 하나로 바꾼다.
    let pieces: Vec<&str> = query
        .split_whitespace()
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .filter(|word| word.chars().count() >= 2)
        .collect();
    let words: Vec<Vec<char>> = pieces
        .iter()
        .map(|word| word.chars().map(fold_char).collect())
        .collect();
    let (windows, missed) = match rule {
        Excerpt::V1 => (v1_windows(&folded, &words, max_chars), Vec::new()),
        Excerpt::V2 => {
            let picked = v2_windows(&folded, &words, max_chars);
            (picked.chunks, picked.missed)
        }
    };
    let (none, some) = match rule {
        Excerpt::V1 => ("그 뒤에는 질의 낱말이 없다", "질의 낱말이 나오는 곳"),
        Excerpt::V2 => (
            "그 뒤에서 질의 어절이 그대로 나오는 곳은 찾지 못했다",
            "질의 어절이 그대로 나오는 곳",
        ),
    };
    // v2 만: 뒤에 나오지만 발췌에 담지 못한 낱말을 적는다(판정자가 빠진 것을 알게).
    let missed = if missed.is_empty() {
        String::new()
    } else {
        let list: Vec<&str> = missed.iter().map(|&i| pieces[i]).collect();
        format!(
            " · 뒤에 나오지만 발췌에 담지 못한 질의 어절: {}",
            list.join(", ")
        )
    };
    let mut out: String = chars[..max_chars].iter().collect();
    if windows.is_empty() {
        out.push_str(&format!(
            "\n\n(앞 {max_chars}자만 보였다 · 전체 {total}자 · {none}{missed})"
        ));
    } else {
        out.push_str(&format!(
            "\n\n(앞 {max_chars}자만 보였다 · 전체 {total}자 · 아래는 그 뒤에서 {some} {}군데의 발췌다{missed})",
            windows.len()
        ));
        for (start, end) in windows {
            let piece: String = chars[start..end].iter().collect();
            out.push_str(&format!("\n\n[… {start}자째부터 …]\n{piece}"));
        }
    }
    out
}

/// v1 의 발췌 창: 앞부분 뒤에서 질의 낱말이 나오는 자리를 문서 순서로 앞에서부터, 바로 앞 창과 겹치지 않는 것만.
/// 파일럿 공식 묶음을 바이트 그대로 다시 만드는 규칙이라 바꾸지 않는다.
fn v1_windows(folded: &[char], words: &[Vec<char>], max_chars: usize) -> Vec<(usize, usize)> {
    let total = folded.len();
    let window = |at: usize| {
        (
            at.saturating_sub(EXCERPT_RADIUS).max(max_chars),
            (at + EXCERPT_RADIUS).min(total),
        )
    };
    let mut hits: Vec<usize> = words
        .iter()
        .flat_map(|word| find(folded, word, max_chars))
        .collect();
    hits.sort_unstable();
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

/// v2 가 고른 발췌.
struct V2Excerpts {
    /// 보일 덩어리(맞닿은 창을 이은 것, 문서 순서).
    chunks: Vec<(usize, usize)>,
    /// 잇기 전 창(문서 순서). 자리 수([`MAX_EXCERPTS`])는 이것으로 센다. 시험이 자리 수 불변식을 보는 데 쓴다.
    #[cfg_attr(not(test), expect(dead_code, reason = "시험만 읽는다"))]
    windows: Vec<(usize, usize)>,
    /// 뒤에 나오지만 어느 덩어리에도 다 담지 못한 낱말(질의 순서의 번호).
    missed: Vec<usize>,
}

/// v2 의 발췌 창과 덩어리, 담지 못한 낱말.
///
/// 1. **대상 낱말**: 앞 `max_chars` 자 안에 다 보이는 낱말은 뺀다. 앞부분 끝에 걸친 출현은 뒤쪽 출현으로 친다
///    (낱말 길이 − 1 자 앞부터 찾고, 그 창은 낱말 첫 글자부터 시작해 낱말을 다 보인다).
/// 2. **순서**: 뒤쪽 출현이 적은 낱말부터, 같으면 질의 순서. 질의에 같은 낱말이 또 있으면 한 번만 본다.
/// 3. **낱말마다** 세 번 돈다. 앞 단계에서 끝나면 뒤 단계는 하지 않는다.
///    - ① **보임**: 출현 하나라도 이미 고른 창들 안에 다 들어 있으면 그 낱말은 보인다. 맞닿은 창은 한 덩어리로
///      보이므로(5) 이어진 창에 걸쳐 있어도 보인다.
///    - ② **늘리기**: 고른 창 **하나에만** 걸친 출현(창 안에서 시작해 끝 밖으로 나가거나, 창 앞에서 시작해 안에서
///      끝남)이 있으면, 문서 순서로 첫 것에 맞춰 그 창의 끝(또는 시작)을 출현까지 늘린다. 새 창을 만들지 않으므로 창이
///      [`MAX_EXCERPTS`] 개여도 한다. 창 둘 이상에 걸친 출현(두 창 사이 틈에 걸침)은 늘리지 않는다. 창 하나에만 걸친
///      출현은 늘어나는 부분이 출현 안이라, 늘린 창이 다른 창과 겹칠 수 없다.
///    - ③ **새 창**: 창이 [`MAX_EXCERPTS`] 개 미만이면 출현을 앞에서부터 본다. 고른 창에 걸친 출현은 건너뛴다(제
///      창은 그 창과 겹치고, 줄이면 낱말이 잘린다). (가) 그 출현의 창이 어느 창과도 겹치지 않으면 고른다. (나)
///      겹치면, 겹치는 창의 끝(앞쪽 창)이나 시작(뒤쪽 창)까지 줄여도 낱말이 다 남을 때 줄인 창을 고른다.
///      걸친 것이 아닌 출현은 낱말이 [`EXCERPT_RADIUS`] 자 이하면 (가)·(나) 가운데 하나가 늘 된다.
/// 4. 남은 자리는 v1 처럼 문서 순서로, 고른 창 어느 것과도 겹치지 않는 출현의 창으로 채운다.
/// 5. **잇기**: 앞 창의 끝이 뒤 창의 시작과 같으면 한 덩어리로 잇는다. 줄인 창은 이웃 창과 맞닿게 놓이는데,
///    따로 보이면 그 사이가 생략된 것처럼 읽힌다. 자리 수는 잇기 전의 창으로 센다.
///
/// 그래서 창이 [`MAX_EXCERPTS`] 개 미만인데 담지 못한 낱말은, 출현마다 창 둘 이상에 걸쳐 있다.
///
/// - v1·첫 v2 는 낱말의 자리가 앞서 고른 창과 겹치기만 하면 건너뛰고, 앞부분에 이미 보이는 낱말에도 자리를 줘서,
///   뒤에 다른 자리가 있는 낱말도 빠질 수 있었다(PR #10 리뷰).
/// - 창 끝에 걸친 낱말은 늘리기 전에는 다른 출현이 없으면 빠졌다(PR #10 재확인).
/// - 출현마다 보임·늘리기·새 창을 차례로 보던 때는, 뒤 출현이 이미 보이거나 늘려 담을 수 있는 낱말도 앞 출현으로
///   새 창을 받아 다른 낱말의 자리를 먹었다(PR #12 리뷰).
fn v2_windows(folded: &[char], words: &[Vec<char>], max_chars: usize) -> V2Excerpts {
    let total = folded.len();
    let mut distinct: Vec<usize> = Vec::new();
    for (i, word) in words.iter().enumerate() {
        if !distinct.iter().any(|&j| words[j] == *word) {
            distinct.push(i);
        }
    }
    let positions: Vec<Vec<usize>> = words
        .iter()
        .map(|word| find(folded, word, max_chars.saturating_sub(word.len() - 1)))
        .collect();
    let in_head: Vec<bool> = words
        .iter()
        .map(|word| !find(&folded[..max_chars], word, 0).is_empty())
        .collect();
    // 걸친 출현(at < max_chars)의 창은 낱말 첫 글자부터다. 그 밖은 v1 과 같다.
    let window = |at: usize| {
        (
            at.saturating_sub(EXCERPT_RADIUS).max(max_chars).min(at),
            (at + EXCERPT_RADIUS).min(total),
        )
    };
    // 창끼리 겹치지 않으므로, 출현의 글자를 앞에서부터 덮는 창을 이어 따라가면 된다(맞닿은 창은 한 덩어리로 보인다).
    let shows = |windows: &[(usize, usize)], at: usize, len: usize| {
        let mut next = at;
        while next < at + len {
            match windows.iter().find(|&&(s, e)| s <= next && next < e) {
                Some(&(_, e)) => next = e,
                None => return false,
            }
        }
        true
    };
    let overlap = |(s, e): (usize, usize), (start, end): (usize, usize)| start < e && s < end;
    let overlaps = |windows: &[(usize, usize)], candidate: (usize, usize)| {
        windows.iter().any(|&window| overlap(window, candidate))
    };
    let mut targets: Vec<usize> = distinct
        .iter()
        .copied()
        .filter(|&i| !in_head[i] && !positions[i].is_empty())
        .collect();
    // 안정 정렬이라 출현 수가 같으면 질의 순서 그대로다.
    targets.sort_by_key(|&i| positions[i].len());
    // 출현 [at, at+len) 과 겹치는 창의 번호.
    let crossed = |windows: &[(usize, usize)], at: usize, len: usize| -> Vec<usize> {
        (0..windows.len())
            .filter(|&k| overlap(windows[k], (at, at + len)))
            .collect()
    };
    let mut windows: Vec<(usize, usize)> = Vec::new();
    for &i in &targets {
        let len = words[i].len();
        let places = &positions[i];
        // ① 보임
        if places.iter().any(|&at| shows(&windows, at, len)) {
            continue;
        }
        // ② 늘리기: 창 하나에만 걸친 첫 출현
        let one = places
            .iter()
            .find_map(|&at| match crossed(&windows, at, len)[..] {
                [k] => Some((k, at)),
                _ => None,
            });
        if let Some((k, at)) = one {
            let (s, e) = windows[k];
            let grown = (s.min(at), e.max(at + len));
            debug_assert!(
                windows
                    .iter()
                    .enumerate()
                    .all(|(j, &other)| j == k || !overlap(other, grown)),
                "창 하나에만 걸친 출현으로 늘린 창은 다른 창과 겹치지 않는다"
            );
            windows[k] = grown;
            continue;
        }
        // ③ 새 창
        if windows.len() == MAX_EXCERPTS {
            continue;
        }
        for &at in places {
            if !crossed(&windows, at, len).is_empty() {
                continue;
            }
            let (start, end) = window(at);
            if !overlaps(&windows, (start, end)) {
                windows.push((start, end));
                break;
            }
            let (mut s, mut e) = (start, end);
            for &(ws, we) in windows.iter().filter(|&&(ws, we)| start < we && ws < end) {
                if ws <= at {
                    s = s.max(we);
                } else {
                    e = e.min(ws);
                }
            }
            if s <= at && at + len <= e {
                windows.push((s, e));
                break;
            }
        }
    }
    let mut hits: Vec<usize> = positions.iter().flatten().copied().collect();
    hits.sort_unstable();
    for at in hits {
        if windows.len() == MAX_EXCERPTS {
            break;
        }
        let candidate = window(at);
        if !overlaps(&windows, candidate) {
            windows.push(candidate);
        }
    }
    windows.sort_unstable();
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    for &(s, e) in &windows {
        match chunks.last_mut() {
            Some(last) if last.1 == s => last.1 = e,
            _ => chunks.push((s, e)),
        }
    }
    let missed = distinct
        .into_iter()
        .filter(|&i| {
            !in_head[i]
                && !positions[i].is_empty()
                && !positions[i]
                    .iter()
                    .any(|&at| shows(&chunks, at, words[i].len()))
        })
        .collect();
    V2Excerpts {
        chunks,
        windows,
        missed,
    }
}

/// 묶음 머리: 질의·정보 요구와 이 파일에 든 문서 수. 나뉜 질의의 조각도 같은 머리를 쓴다(문서 수만 조각의 것).
fn packet_head(qid: &str, query: &str, need: &str, docs: usize) -> String {
    format!("# {qid}\n\n질의: {query}\n\n정보 요구: {need}\n\n문서 {docs}개.\n\n")
}

/// 나뉜 질의의 조각 묶음 파일 이름(`index` 는 0 부터). 번호는 조각 수의 자릿수(적어도 두 자리)로 0 을 채워,
/// 이름으로 정렬하면 조각 순서다. 예: `p07.part-01.md`.
pub fn part_file(qid: &str, index: usize, count: usize) -> String {
    let width = count.to_string().len().max(2);
    format!("{qid}.part-{:0width$}.md", index + 1)
}

/// `name` 이 `qid` 의 조각 묶음 파일 꼴(`<qid>.part-<숫자>.md`)인지.
fn is_part_file(name: &str, qid: &str) -> bool {
    name.strip_prefix(qid)
        .and_then(|rest| rest.strip_prefix(".part-"))
        .and_then(|rest| rest.strip_suffix(".md"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// 질의 하나의 쌍을 묶음 순서대로 연속 조각으로 나눈다. `sections` 는 문서마다 묶음에서 차지하는 글자 수,
/// `head(n)` 은 문서 n개짜리 머리의 글자 수다. 묶음 전체가 `limit` 안이면 조각 하나다. 아니면 앞에서부터 담는다:
/// 쌍을 하나씩 더하다가 조각이 `limit` 를 넘으면 그 쌍부터 새 조각을 연다. 혼자 `limit` 를 넘는 쌍은 혼자 조각이 된다.
fn split_ranges(
    sections: &[usize],
    head: impl Fn(usize) -> usize,
    limit: usize,
) -> Vec<Range<usize>> {
    if head(sections.len()) + sections.iter().sum::<usize>() <= limit {
        // 범위 하나짜리 목록(`vec![0..n]` 은 clippy 가 범위의 원소 목록으로 오해할 수 있다고 막는다).
        return std::iter::once(0..sections.len()).collect();
    }
    let mut ranges = Vec::new();
    let (mut start, mut body) = (0, 0);
    for (i, &size) in sections.iter().enumerate() {
        if i > start && head(i - start + 1) + body + size > limit {
            ranges.push(start..i);
            (start, body) = (i, 0);
        }
        body += size;
    }
    ranges.push(start..sections.len());
    ranges
}

/// 묶음 나누기(`--max-packet-chars`) 집계. 글자 수는 묶음 파일의 문자 수다.
#[derive(Debug, Default, Serialize)]
pub struct SplitStats {
    /// 나뉜 질의 수와 그 조각 수.
    pub queries: usize,
    pub parts: usize,
    /// 나뉜 질의 조각의 최대·중앙 글자 수.
    pub max_part_chars: usize,
    pub median_part_chars: f64,
    /// 머리와 그 문서만으로 한도를 넘어 혼자 조각이 된 쌍(쌍이 하나뿐이라 나뉘지 않은 질의의 쌍도 센다).
    pub oversize_pairs: usize,
    /// 나눈 뒤 쓴 묶음 파일(나뉘지 않은 `<qid>.md` 포함) 가운데 가장 긴 것의 글자 수.
    pub max_file_chars: usize,
}

/// [`write`] 가 쓴 묶음의 나누기 결과.
#[derive(Debug, Default)]
pub struct Written {
    /// 나뉜 질의 → 조각별 docid(묶음 순서). 나뉘지 않은 질의는 없다.
    pub parts: BTreeMap<String, Vec<Vec<String>>>,
    pub stats: SplitStats,
}

/// `pool.json` 에 나누기 기록을 더한다: `max_packet_chars`·`parts`(나뉜 질의마다 조각별 docid)·`split_stats`.
/// 나누지 않았으면(`max_packet_chars` 0) 아무것도 더하지 않는다 — 나누기 전의 `pool.json` 과 바이트가 같다.
pub fn record_split(meta: &mut serde_json::Value, max_packet_chars: usize, written: &Written) {
    if max_packet_chars == 0 {
        return;
    }
    meta["max_packet_chars"] = max_packet_chars.into();
    meta["parts"] = serde_json::json!(written.parts);
    meta["split_stats"] = serde_json::json!(written.stats);
}

/// `out_dir` 에 `pool.tsv`(qid\tdocid, 섞인 순서)와 질의별 `<qid>.md` 를 쓴다. 긴 본문은 `rule` 로 발췌한다.
/// 문서가 없는 질의(`--depth 0` 에서 추가 문서가 없는 질의)는 `<qid>.md` 를 쓰지 않는다(판정할 것이 없다).
///
/// `max_packet_chars` 가 0 보다 크고 `<qid>.md` 가 그 글자 수를 넘으면, 그 질의는 `<qid>.md` 대신 조각 파일
/// ([`part_file`])로 나눠 쓴다([`split_ranges`]). 조각마다 머리는 같고 문서 수만 조각의 것이다. `pool.tsv` 는
/// 나누기와 무관하다. 0 이면 나누지 않는다.
///
/// `out_dir` 이 이미 있으면 같은 이름의 파일만 덮어쓰고 다른 파일은 지우지 않는다. 다만 이번에 쓴 질의의 다른
/// 꼴(나뉜 질의의 `<qid>.md`, 나뉘지 않았거나 조각 수가 준 질의의 남은 조각 파일)은 지운다.
#[allow(clippy::too_many_arguments)]
pub fn write(
    out_dir: &Path,
    pool: &BTreeMap<String, Vec<String>>,
    topics: &[(String, String)],
    needs: &HashMap<String, String>,
    docs: &HashMap<String, Doc<'_>>,
    max_chars: usize,
    rule: Excerpt,
    max_packet_chars: usize,
) -> Result<Written> {
    fs::create_dir_all(out_dir)?;
    let qids: BTreeSet<&str> = topics.iter().map(|(qid, _)| qid.as_str()).collect();
    let mut present = BTreeSet::new();
    for entry in fs::read_dir(out_dir)? {
        if let Ok(name) = entry?.file_name().into_string() {
            present.insert(name);
        }
    }
    let mut written = Written::default();
    let mut part_sizes = Vec::new();
    let mut table = String::new();
    for (qid, query) in topics {
        let Some(list) = pool.get(qid).filter(|list| !list.is_empty()) else {
            continue;
        };
        let need = needs.get(qid).map_or("(설명 없음)", String::as_str);
        let mut sections = Vec::with_capacity(list.len());
        for docid in list {
            writeln!(table, "{qid}\t{docid}")?;
            let doc = docs
                .get(docid)
                .with_context(|| format!("풀 문서 {docid} 가 말뭉치에 없다"))?;
            sections.push(format!(
                "---\n\n## {docid}\n\n경로: {}\n\n{}\n\n",
                doc.path,
                render(doc.text, query, max_chars, rule)
            ));
        }
        let page = |range: Range<usize>| -> String {
            let mut page = packet_head(qid, query, need, range.len());
            sections[range]
                .iter()
                .for_each(|section| page.push_str(section));
            page
        };
        let ranges = if max_packet_chars == 0 {
            std::iter::once(0..list.len()).collect()
        } else {
            let sizes: Vec<usize> = sections.iter().map(|s| s.chars().count()).collect();
            let head = |n: usize| packet_head(qid, query, need, n).chars().count();
            split_ranges(&sizes, head, max_packet_chars)
        };
        // 이번에 쓰는 이름. 이 질의의 다른 꼴로 남은 파일은 지운다(다른 질의의 묶음 이름은 건드리지 않는다).
        let mut names = Vec::with_capacity(ranges.len());
        if ranges.len() == 1 {
            names.push(format!("{qid}.md"));
        } else {
            for index in 0..ranges.len() {
                let name = part_file(qid, index, ranges.len());
                let stem = name.strip_suffix(".md").unwrap_or(&name);
                ensure!(
                    !qids.contains(stem),
                    "질의 {qid} 의 조각 파일 {name} 이 질의 {stem} 의 묶음 이름과 같다"
                );
                names.push(name);
            }
        }
        for (range, name) in ranges.iter().zip(&names) {
            let text = page(range.clone());
            let chars = text.chars().count();
            if max_packet_chars > 0 && range.len() == 1 && chars > max_packet_chars {
                written.stats.oversize_pairs += 1;
            }
            if ranges.len() > 1 {
                part_sizes.push(chars);
            }
            written.stats.max_file_chars = written.stats.max_file_chars.max(chars);
            fs::write(out_dir.join(name), text)?;
        }
        let whole = format!("{qid}.md");
        for name in &present {
            let other_part =
                is_part_file(name, qid) && !qids.contains(name.strip_suffix(".md").unwrap_or(name));
            let stale = (*name == whole || other_part) && !names.contains(name);
            if stale {
                fs::remove_file(out_dir.join(name))?;
            }
        }
        if ranges.len() > 1 {
            written.stats.queries += 1;
            written.stats.parts += ranges.len();
            written.parts.insert(
                qid.clone(),
                ranges
                    .iter()
                    .map(|range| list[range.clone()].to_vec())
                    .collect(),
            );
        }
    }
    fs::write(out_dir.join("pool.tsv"), table)?;
    part_sizes.sort_unstable();
    written.stats.max_part_chars = part_sizes.last().copied().unwrap_or(0);
    written.stats.median_part_chars = match part_sizes.len() {
        0 => 0.0,
        n if n % 2 == 1 => part_sizes[n / 2] as f64,
        n => (part_sizes[n / 2 - 1] + part_sizes[n / 2]) as f64 / 2.0,
    };
    Ok(written)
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

    /// `hapax-eval unjudged` 의 출력이 `--extra` 로 읽히고, 그 `--topics` 해석이 이쪽과 같다.
    #[test]
    fn unjudged_output_is_read_as_extra_and_topics_agree() {
        use hapax_eval::unjudged;
        let dir = std::env::temp_dir().join(format!("hapax-pool-unjudged-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let topics_text = "# 머리\nq1\t첫 질의\n\nq2\t둘째\n";
        let topics_path = dir.join("topics.tsv");
        fs::write(&topics_path, topics_text).unwrap();
        let topics = unjudged::read_topics(topics_text).unwrap();
        let ours: Vec<String> = read_unique_pairs(&topics_path)
            .unwrap()
            .into_iter()
            .map(|(qid, _)| qid)
            .collect();
        assert_eq!(topics, ours);

        let a = run("q1 Q0 a 1 2 t\nq1 Q0 b 2 1 t\nq2 Q0 c 1 1 t\n");
        let judged = HashMap::from([(("q1".to_owned(), "b".to_owned()), 0)]);
        let found = unjudged::unjudged(&judged, &[("a".to_owned(), &a)], Some(&topics), 2).unwrap();
        let mut bytes = Vec::new();
        hapax_eval::merge::write_pairs(&mut bytes, &found.list).unwrap();
        let extra_path = dir.join("unjudged.tsv");
        fs::write(&extra_path, &bytes).unwrap();
        let read = read_pairs(&extra_path).unwrap();
        assert_eq!(read, found.list);
        // `--depth 0 --extra` 의 풀은 그 쌍만 든다.
        let (built, stats) = build(&[a], &topics, 0, &read, 7);
        assert_eq!((stats.pairs, stats.extra_added), (2, 2));
        assert_eq!(
            (built["q1"].as_slice(), built["q2"].as_slice()),
            (&["a".to_owned()][..], &["c".to_owned()][..])
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn queries_without_documents_get_no_packet() {
        let dir = std::env::temp_dir().join(format!("hapax-pool-write-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // `--depth 0 --extra` 에서 q2 에는 추가 문서가 없다.
        let (built, stats) = build(
            &[],
            &["q1".into(), "q2".into()],
            0,
            &[("q1".into(), "d1".into())],
            7,
        );
        let topics = [("q1".into(), "하나".into()), ("q2".into(), "둘".into())];
        let docs = HashMap::from([(
            "d1".to_owned(),
            Doc {
                path: "a.md",
                text: "본문",
            },
        )]);
        write(
            &dir,
            &built,
            &topics,
            &HashMap::new(),
            &docs,
            100,
            Excerpt::V2,
            0,
        )
        .unwrap();
        assert!(dir.join("q1.md").exists());
        assert!(!dir.join("q2.md").exists());
        assert_eq!(
            fs::read_to_string(dir.join("pool.tsv")).unwrap(),
            "q1\td1\n"
        );
        assert_eq!((stats.queries, stats.pairs), (2, 1));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 묶음 한 파일의 바이트(나누기 전과 같아야 한다).
    #[test]
    fn packet_bytes_are_fixed() {
        let dir = std::env::temp_dir().join(format!("hapax-pool-bytes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let pool = BTreeMap::from([("q1".to_owned(), vec!["d2".to_owned(), "d1".to_owned()])]);
        let topics = [("q1".to_owned(), "질의 글".to_owned())];
        let needs = HashMap::from([("q1".to_owned(), "요구".to_owned())]);
        let docs = HashMap::from([
            (
                "d1".to_owned(),
                Doc {
                    path: "a.md",
                    text: "본문 하나",
                },
            ),
            (
                "d2".to_owned(),
                Doc {
                    path: "b/c.md",
                    text: "본문 둘",
                },
            ),
        ]);
        // 나누지 않음(0)과, 묶음이 한도 안인 나누기는 같은 바이트다.
        let golden = "# q1\n\n질의: 질의 글\n\n정보 요구: 요구\n\n문서 2개.\n\n\
             ---\n\n## d2\n\n경로: b/c.md\n\n본문 둘\n\n\
             ---\n\n## d1\n\n경로: a.md\n\n본문 하나\n\n";
        let limit = golden.chars().count();
        let written = write(&dir, &pool, &topics, &needs, &docs, 100, Excerpt::V2, limit).unwrap();
        assert!(written.parts.is_empty());
        assert_eq!(fs::read_to_string(dir.join("q1.md")).unwrap(), golden);
        let written = write(&dir, &pool, &topics, &needs, &docs, 100, Excerpt::V2, 0).unwrap();
        assert!(written.parts.is_empty());
        let mut meta = serde_json::json!({"seed": 1});
        record_split(&mut meta, 0, &written);
        assert_eq!(
            meta,
            serde_json::json!({"seed": 1}),
            "0 이면 pool.json 에 칸을 더하지 않는다"
        );
        assert_eq!(
            fs::read_to_string(dir.join("q1.md")).unwrap(),
            "# q1\n\n질의: 질의 글\n\n정보 요구: 요구\n\n문서 2개.\n\n\
             ---\n\n## d2\n\n경로: b/c.md\n\n본문 둘\n\n\
             ---\n\n## d1\n\n경로: a.md\n\n본문 하나\n\n"
        );
        assert_eq!(
            fs::read_to_string(dir.join("pool.tsv")).unwrap(),
            "q1\td2\nq1\td1\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 나누기: 묶음 순서 그대로 앞에서부터 담고, 한도를 넘으면 새 조각을 연다. 혼자 넘는 쌍은 혼자 조각이다.
    #[test]
    fn long_packets_are_split_in_shown_order() {
        let dir = std::env::temp_dir().join(format!("hapax-pool-split-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let texts: Vec<(String, String)> = [
            ("d1", 100),
            ("d2", 100),
            ("d3", 100),
            ("d4", 500),
            ("d5", 100),
        ]
        .iter()
        .map(|(id, len)| ((*id).to_owned(), "x".repeat(*len)))
        .chain([
            ("e1".to_owned(), "y".repeat(500)),
            ("f1".to_owned(), "짧다".to_owned()),
        ])
        .collect();
        let docs: HashMap<String, Doc<'_>> = texts
            .iter()
            .map(|(id, text)| (id.clone(), Doc { path: "n.md", text }))
            .collect();
        let ids = |list: &[&str]| list.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        let pool = BTreeMap::from([
            ("q".to_owned(), ids(&["d1", "d2", "d3", "d4", "d5"])),
            ("r".to_owned(), ids(&["e1"])),
            ("s".to_owned(), ids(&["f1"])),
        ]);
        let topics = [
            ("q".to_owned(), "x".to_owned()),
            ("r".to_owned(), "y".to_owned()),
            ("s".to_owned(), "z".to_owned()),
        ];
        let needs = HashMap::new();
        let section = |id: &str| {
            let text = &texts.iter().find(|(d, _)| d == id).unwrap().1;
            format!("---\n\n## {id}\n\n경로: n.md\n\n{text}\n\n")
        };
        let head = |n: usize| packet_head("q", "x", "(설명 없음)", n);
        let chars = |text: &str| text.chars().count();
        // 한도는 d1·d2 두 쌍이 꼭 맞는 크기다.
        let limit = chars(&head(2)) + chars(&section("d1")) + chars(&section("d2"));
        let write_with = |limit: usize| {
            write(
                &dir,
                &pool,
                &topics,
                &needs,
                &docs,
                10_000,
                Excerpt::V2,
                limit,
            )
            .unwrap()
        };
        let written = write_with(limit);
        let parts = [ids(&["d1", "d2"]), ids(&["d3"]), ids(&["d4"]), ids(&["d5"])];
        assert_eq!(
            written.parts,
            BTreeMap::from([("q".to_owned(), parts.to_vec())])
        );
        // 조각마다 머리는 같고 문서 수만 조각의 것이다. 조각을 이으면 나누지 않은 본문 순서 그대로다.
        for (index, part) in parts.iter().enumerate() {
            let mut expected = head(part.len());
            part.iter().for_each(|id| expected.push_str(&section(id)));
            let name = part_file("q", index, parts.len());
            assert_eq!(
                fs::read_to_string(dir.join(&name)).unwrap(),
                expected,
                "{name}"
            );
            assert!(chars(&expected) <= limit || part.len() == 1);
        }
        assert!(!dir.join("q.md").exists(), "나뉜 질의는 조각 파일만 둔다");
        // 한 쌍뿐인 질의는 혼자 한도를 넘어도 나누지 않는다(조각 하나가 곧 묶음이다).
        assert!(dir.join("r.md").exists() && dir.join("s.md").exists());
        assert!(!dir.join(part_file("r", 0, 1)).exists());
        assert_eq!(
            fs::read_to_string(dir.join("pool.tsv")).unwrap(),
            "q\td1\nq\td2\nq\td3\nq\td4\nq\td5\nr\te1\ns\tf1\n",
            "pool.tsv 는 나누기와 무관하다"
        );
        let stats = &written.stats;
        assert_eq!(
            (stats.queries, stats.parts, stats.oversize_pairs),
            (1, 4, 2)
        );
        let d4 = chars(&head(1)) + chars(&section("d4"));
        assert_eq!(stats.max_part_chars, d4);
        let mut sizes = [limit, chars(&head(1)) + chars(&section("d3")), d4, 0];
        sizes[3] = chars(&head(1)) + chars(&section("d5"));
        sizes.sort_unstable();
        assert_eq!(stats.median_part_chars, (sizes[1] + sizes[2]) as f64 / 2.0);
        assert_eq!(
            stats.max_file_chars,
            d4.max(chars(&fs::read_to_string(dir.join("r.md")).unwrap()))
        );
        // pool.json 기록.
        let mut meta = serde_json::json!({"seed": 1});
        record_split(&mut meta, limit, &written);
        assert_eq!(meta["max_packet_chars"], limit);
        assert_eq!(meta["parts"]["q"], serde_json::json!(parts));
        assert_eq!(
            meta["parts"].as_object().unwrap().len(),
            1,
            "나뉜 질의만 적는다"
        );
        assert_eq!(meta["split_stats"]["parts"], 4);
        // 경계: 한 자 모자라면 d1·d2 도 나뉜다.
        let tighter = write_with(limit - 1);
        let alone: Vec<Vec<String>> = ["d1", "d2", "d3", "d4", "d5"]
            .iter()
            .map(|id| ids(&[id]))
            .collect();
        assert_eq!(tighter.parts["q"], alone);
        assert!(dir.join(part_file("q", 4, 5)).exists());
        // 같은 폴더에 다시 쓰면 그 질의의 다른 꼴은 지운다.
        write_with(0);
        assert!(dir.join("q.md").exists());
        let left: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.contains(".part-"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        write_with(limit);
        assert!(!dir.join("q.md").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn part_files_sort_in_order_and_do_not_shadow_queries() {
        assert_eq!(part_file("p1", 0, 3), "p1.part-01.md");
        assert_eq!(part_file("p1", 8, 120), "p1.part-009.md");
        let names: Vec<String> = (0..12).map(|i| part_file("p1", i, 12)).collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(sorted, names);
        assert!(is_part_file("p1.part-01.md", "p1"));
        assert!(!is_part_file("p1.part-.md", "p1") && !is_part_file("p1.md", "p1"));
        assert!(!is_part_file("p10.part-01.md", "p1"));
        // 조각 이름이 다른 질의의 묶음 이름과 같으면 멈춘다.
        let dir = std::env::temp_dir().join(format!("hapax-pool-shadow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let text = "x".repeat(200);
        let docs = HashMap::from([
            (
                "a".to_owned(),
                Doc {
                    path: "a.md",
                    text: &text,
                },
            ),
            (
                "b".to_owned(),
                Doc {
                    path: "b.md",
                    text: &text,
                },
            ),
        ]);
        let pool = BTreeMap::from([
            ("q".to_owned(), vec!["a".to_owned(), "b".to_owned()]),
            ("q.part-01".to_owned(), vec!["a".to_owned()]),
        ]);
        let topics = [
            ("q".to_owned(), "x".to_owned()),
            ("q.part-01".to_owned(), "x".to_owned()),
        ];
        let error = write(
            &dir,
            &pool,
            &topics,
            &HashMap::new(),
            &docs,
            1000,
            Excerpt::V2,
            300,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("묶음 이름과 같다"), "{error}");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 머리의 "문서 n개." 는 n 이 9 → 10 으로 넘어갈 때 한 자 길어진다. 조각 크기는 그 자릿수까지 잰다.
    #[test]
    fn part_size_counts_the_digits_of_the_document_count() {
        let dir = std::env::temp_dir().join(format!("hapax-pool-digits-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let ids: Vec<String> = (1..=11).map(|i| format!("d{i:02}")).collect();
        let text = "x".repeat(50);
        let docs: HashMap<String, Doc<'_>> = ids
            .iter()
            .map(|id| {
                (
                    id.clone(),
                    Doc {
                        path: "n.md",
                        text: &text,
                    },
                )
            })
            .collect();
        let pool = BTreeMap::from([("q".to_owned(), ids.clone())]);
        let topics = [("q".to_owned(), "x".to_owned())];
        let head = |n: usize| packet_head("q", "x", "(설명 없음)", n).chars().count();
        assert_eq!(head(10), head(9) + 1);
        // 쌍마다 절의 길이는 같다(docid 길이가 같다).
        let section = format!("---\n\n## d01\n\n경로: n.md\n\n{text}\n\n")
            .chars()
            .count();
        let write_with = |limit: usize| {
            write(
                &dir,
                &pool,
                &topics,
                &HashMap::new(),
                &docs,
                10_000,
                Excerpt::V2,
                limit,
            )
            .unwrap()
        };
        let sizes =
            |written: &Written| -> Vec<usize> { written.parts["q"].iter().map(Vec::len).collect() };
        // 문서 10개짜리 조각이 꼭 맞는 한도: 앞 10쌍이 한 조각이다.
        let fit = head(10) + 10 * section;
        assert_eq!(sizes(&write_with(fit)), [10, 1]);
        let first = fs::read_to_string(dir.join(part_file("q", 0, 2))).unwrap();
        assert!(first.contains("\n문서 10개.\n"));
        assert_eq!(first.chars().count(), fit);
        // 한 자 모자라면 열째 쌍은 다음 조각으로 간다(문서 9개 머리로 재면 들어가 보인다).
        assert_eq!(sizes(&write_with(fit - 1)), [9, 2]);
        assert!(
            fs::read_to_string(dir.join(part_file("q", 0, 2)))
                .unwrap()
                .contains("\n문서 9개.\n")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// 같은 폴더에 다시 쓸 때 다른 꼴 지우기는 이번 질의의 남은 꼴만 지운다. 이름이 `<qid>.part-01` 꼴인 다른 질의의
    /// 묶음은 남는다.
    #[test]
    fn rewriting_keeps_another_query_named_like_a_part() {
        let dir = std::env::temp_dir().join(format!("hapax-pool-keep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let docs = HashMap::from([
            (
                "a".to_owned(),
                Doc {
                    path: "a.md",
                    text: "본문",
                },
            ),
            (
                "b".to_owned(),
                Doc {
                    path: "b.md",
                    text: "본문",
                },
            ),
        ]);
        let pool = BTreeMap::from([
            ("q".to_owned(), vec!["a".to_owned()]),
            ("q.part-01".to_owned(), vec!["b".to_owned()]),
        ]);
        // 조각 이름 꼴인 질의를 먼저 쓴다. 둘째 쓰기에서 q 의 다른 꼴 지우기가 그 묶음을 보게 된다.
        let topics = [
            ("q.part-01".to_owned(), "x".to_owned()),
            ("q".to_owned(), "x".to_owned()),
        ];
        for round in 0..2 {
            for limit in [0, 1_000] {
                write(
                    &dir,
                    &pool,
                    &topics,
                    &HashMap::new(),
                    &docs,
                    1000,
                    Excerpt::V2,
                    limit,
                )
                .unwrap();
                assert!(
                    dir.join("q.md").exists() && dir.join("q.part-01.md").exists(),
                    "{round}·{limit}"
                );
            }
        }
        fs::remove_dir_all(&dir).unwrap();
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
    fn v2_matches_v1_for_a_single_word() {
        // 질의 낱말이 하나면 v2 도 그 첫 자리부터 문서 순서로 고르므로 발췌 자리가 v1 과 같다(문구만 다르다).
        // 낱말이 여럿이면 v2 는 뒤쪽 출현이 적은 낱말을 먼저 보이므로 첫 창의 중심이 달라질 수 있다.
        let gap = "가".repeat(1000);
        let text =
            format!("머리말머리말머리말머{gap}Notion 설정{gap}notion{gap}NOTION{gap}notion 끝");
        let v1 = render(&text, "notion", 10, Excerpt::V1);
        let v2 = render(&text, "notion", 10, Excerpt::V2);
        assert_eq!(
            v1.replace("질의 낱말이 나오는 곳", "질의 어절이 그대로 나오는 곳"),
            v2
        );
        assert_eq!(Excerpt::V1.label(), "v1");
        assert_eq!(Excerpt::V2.label(), "v2");
    }

    /// `len` 자 채움 글("가")의 정한 자리(문자 번호)에 낱말을 둔다.
    fn placed(len: usize, words: &[(usize, &str)]) -> String {
        let mut chars = vec!['가'; len];
        for (at, word) in words {
            for (k, c) in word.chars().enumerate() {
                chars[at + k] = c;
            }
        }
        chars.into_iter().collect()
    }

    const MISSED: &str = "뒤에 나오지만 발췌에 담지 못한 질의 어절";

    #[test]
    fn v2_shrinks_a_window_instead_of_dropping_a_word_whose_place_overlaps() {
        // PR #10 리뷰(Opus) 반례: 베타의 첫 자리(1500)가 알파 첫 자리(1000)의 창 바로 밖이라 창끼리 겹친다.
        // 첫 v2 는 알파 창만 셋 보이고 베타(9000자째도)를 하나도 보이지 못했다.
        let text = placed(
            10_000,
            &[
                (1000, "알파"),
                (3000, "알파"),
                (5000, "알파"),
                (7000, "알파"),
                (1500, "베타"),
                (9000, "베타"),
            ],
        );
        let v2 = render(&text, "알파 베타", 10, Excerpt::V2);
        // 베타(출현 2)가 먼저 [1100, 1900) 을 받고, 알파 1000자째의 창은 그 시작까지 줄여 [600, 1100) 이 된다.
        // 남은 한 자리는 문서 순서로 알파 3000자째다. 맞닿은 두 창은 [600, 1900) 한 덩어리로 보인다(PR #10 재확인:
        // 따로 보이면 `[… 1100자째부터 …]` 가 문장 중간에 끼어 그 사이가 생략된 것처럼 읽힌다).
        for start in [600, 2600] {
            assert!(v2.contains(&format!("[… {start}자째부터 …]")), "{start}");
        }
        assert!(!v2.contains("[… 1100자째부터 …]"));
        assert_eq!(v2.matches("[… ").count(), 2);
        assert!(v2.contains("2군데의 발췌다)"));
        let chunk: String = text.chars().skip(600).take(1300).collect();
        assert!(v2.contains(&format!("[… 600자째부터 …]\n{chunk}\n\n[… 2600자째부터")));
        assert!(v2.contains("베타") && v2.contains("알파"));
        assert!(!v2.contains(MISSED));
        // v1 은 베타를 보이지 못한다(파일럿 재현을 위해 그대로 둔다).
        assert!(!render(&text, "알파 베타", 10, Excerpt::V1).contains("베타"));
        // Sonnet 반례도 같은 꼴이다: 둘째 낱말의 유일한 자리가 첫 낱말 창 끝에서 100자 뒤.
        let text = placed(5000, &[(1000, "감마"), (1500, "델타")]);
        let v2 = render(&text, "감마 델타", 10, Excerpt::V2);
        assert!(v2.contains("감마") && v2.contains("델타"), "{v2}");
        assert!(!v2.contains(MISSED));
    }

    #[test]
    fn v2_grows_a_window_to_hold_a_word_crossing_its_edge() {
        // PR #10 재확인 반례: 에이 1000자째의 창은 [600, 1400) 이고 씨이(1399–1400자째)는 그 끝에 걸친다. 씨이의
        // 제 창은 에이 창과 겹치고 줄이면 낱말이 잘려, 다른 출현이 없으면 자리가 남아도 빠졌다.
        let text = placed(10_000, &[(1000, "에이"), (1399, "씨이"), (2202, "비이")]);
        let v2 = render(&text, "에이 비이 씨이", 10, Excerpt::V2);
        // 새 창을 만들지 않고 에이 창의 끝을 씨이 끝(1401)까지 늘린다.
        let grown: String = text.chars().skip(600).take(801).collect();
        assert!(
            v2.contains(&format!("[… 600자째부터 …]\n{grown}\n\n")),
            "{v2}"
        );
        assert!(grown.ends_with("씨이"));
        assert!(v2.contains("2군데의 발췌다)"), "{v2}");
        assert!(!v2.contains(MISSED), "{v2}");
        // 반대쪽: 창 앞에서 시작해 안에서 끝나는 낱말(599–600자째)은 창 시작을 낱말 시작까지 당긴다.
        let text = placed(10_000, &[(1000, "에이"), (599, "씨이")]);
        let v2 = render(&text, "에이 씨이", 10, Excerpt::V2);
        assert!(v2.contains("[… 599자째부터 …]\n씨이"), "{v2}");
        assert!(
            v2.contains("1군데의 발췌다)") && !v2.contains(MISSED),
            "{v2}"
        );
        // 맞닿은 두 창(에이 [600, 1400)·비이 [1400, 2200))의 이음매에 걸친 낱말은 이은 덩어리에 다 보인다.
        let text = placed(10_000, &[(1000, "에이"), (1800, "비이"), (1399, "씨이")]);
        let v2 = render(&text, "에이 비이 씨이", 10, Excerpt::V2);
        assert!(v2.contains("[… 600자째부터 …]"), "{v2}");
        assert!(
            v2.contains("1군데의 발췌다)") && !v2.contains(MISSED),
            "{v2}"
        );
        // 두 창 사이 틈(1400–1401자째)에 걸친 낱말은 어느 창을 늘려도 다른 창과 겹치므로 늘리지 않고 다음 출현으로 간다.
        let blocked = [(1000, "에이"), (1802, "비이"), (1399, "씨이씨이")];
        let text = placed(10_000, &blocked);
        let v2 = render(&text, "에이 비이 씨이씨이", 10, Excerpt::V2);
        assert!(v2.contains(&format!("{MISSED}: 씨이씨이)")), "{v2}");
        let text = placed(
            10_000,
            &[blocked[0], blocked[1], blocked[2], (5000, "씨이씨이")],
        );
        let v2 = render(&text, "에이 비이 씨이씨이", 10, Excerpt::V2);
        assert!(
            v2.contains("[… 4600자째부터 …]") && !v2.contains(MISSED),
            "{v2}"
        );
        // 창이 다 찼어도(셋) 늘리기는 한다 — 창 수가 늘지 않는다.
        let text = placed(
            10_000,
            &[
                (1000, "하나"),
                (3000, "두울"),
                (5000, "세엣"),
                (5399, "네엣"),
            ],
        );
        let v2 = render(&text, "하나 두울 세엣 네엣", 10, Excerpt::V2);
        assert!(
            v2.contains("3군데의 발췌다)") && !v2.contains(MISSED),
            "{v2}"
        );
        // v1 은 그대로다: 걸친 낱말을 담지 않는다.
        let text = placed(10_000, &[(1000, "에이"), (1399, "씨이"), (2202, "비이")]);
        let v1 = render(&text, "에이 비이 씨이", 10, Excerpt::V1);
        assert!(v1.contains(&format!(
            "[… 600자째부터 …]\n{}\n\n",
            &grown[..grown.len() - "이".len()]
        )));
    }

    /// 무작위 글 하나에서 v2 의 불변식을 본다.
    ///
    /// - 덩어리: 3개 이하, 문서 순서, 서로 겹치지도 맞닿지도 않는다(맞닿으면 이었어야 한다), 덩어리마다 질의 낱말
    ///   하나가 온전히 들어 있다. 덩어리는 창을 이은 것이다.
    /// - 담지 못했다고 적은 낱말은 어느 덩어리에도 온전히 없고, 적지 않은 대상 낱말(앞부분에 없고 뒤에 출현이 있는
    ///   낱말)은 어느 덩어리에 온전히 보인다.
    /// - 창이 3개 미만인데 담지 못한 낱말은, 출현마다 창 둘 이상에 걸쳐 있다(창 하나에만 걸친 출현은 늘려 담고,
    ///   걸치지 않은 출현은 새 창이나 줄인 창으로 담는다).
    fn check_v2(text: &[char], query: &[Vec<char>], max_chars: usize) {
        let picked = v2_windows(text, query, max_chars);
        let (chunks, windows) = (&picked.chunks, &picked.windows);
        assert!(windows.len() <= MAX_EXCERPTS, "{windows:?}");
        for pair in windows.windows(2) {
            assert!(pair[0].1 <= pair[1].0, "{windows:?}");
        }
        let mut joined: Vec<(usize, usize)> = Vec::new();
        for &(s, e) in windows {
            match joined.last_mut() {
                Some(last) if last.1 == s => last.1 = e,
                _ => joined.push((s, e)),
            }
        }
        assert_eq!(&joined, chunks);
        for pair in chunks.windows(2) {
            assert!(pair[0].1 < pair[1].0, "{chunks:?}");
        }
        let shown = |word: &[char]| {
            chunks
                .iter()
                .any(|&(s, e)| !find(&text[s..e], word, 0).is_empty())
        };
        for &(s, e) in chunks {
            assert!(s < e && e <= text.len(), "{chunks:?}");
            assert!(
                query
                    .iter()
                    .any(|word| !find(&text[s..e], word, 0).is_empty()),
                "{chunks:?}"
            );
        }
        for word in query {
            let missed = picked.missed.iter().any(|&i| query[i] == *word);
            let places = find(text, word, max_chars.saturating_sub(word.len() - 1));
            let target = find(&text[..max_chars], word, 0).is_empty() && !places.is_empty();
            if !missed {
                assert!(!target || shown(word), "{chunks:?} {word:?}");
                continue;
            }
            assert!(target && !shown(word), "{chunks:?} {word:?}");
            if windows.len() < MAX_EXCERPTS {
                for at in places {
                    let crossed = windows
                        .iter()
                        .filter(|&&(s, e)| at < e && s < at + word.len())
                        .count();
                    assert!(crossed >= 2, "{windows:?} {word:?} {at}");
                }
            }
        }
    }

    #[test]
    fn v2_chunks_are_apart_in_order_and_each_holds_a_word() {
        // 무작위 글(낱말이 서로 겹치거나 앞부분 끝에 걸치기도 한다)에서 [`check_v2`] 의 불변식을 본다.
        let vocab = ["가나", "나다", "다라마", "라마"];
        let mut rng = SplitMix64::new(20_261_210);
        let mut pick = |n: usize| rng.below(n as u64) as usize;
        for _ in 0..5000 {
            let total = 300 + pick(3000);
            let mut text = vec!['ㅎ'; total];
            for _ in 0..pick(12) {
                let word: Vec<char> = vocab[pick(vocab.len())].chars().collect();
                let at = pick(total - word.len());
                text[at..at + word.len()].copy_from_slice(&word);
            }
            let query: Vec<Vec<char>> = (0..1 + pick(4))
                .map(|_| vocab[pick(vocab.len())].chars().collect())
                .collect();
            check_v2(&text, &query, pick(200));
        }
        // 창 끝 근처: 낱말 몇을 띄엄띄엄 두고, 다른 낱말을 그 창 끝(± 반경)에 걸치거나 바로 붙여 둔다.
        let mut rng = SplitMix64::new(20_261_211);
        let mut pick = |n: usize| rng.below(n as u64) as usize;
        for _ in 0..5000 {
            let total = 2000 + pick(6000);
            let mut text = vec!['ㅎ'; total];
            let mut anchors = Vec::new();
            for _ in 0..1 + pick(3) {
                let word: Vec<char> = vocab[pick(vocab.len())].chars().collect();
                let at = 200 + pick(total - 210);
                text[at..at + word.len()].copy_from_slice(&word);
                anchors.push(at);
            }
            for _ in 0..1 + pick(4) {
                let word: Vec<char> = vocab[pick(vocab.len())].chars().collect();
                let anchor = anchors[pick(anchors.len())];
                let edge = if pick(2) == 0 {
                    anchor + EXCERPT_RADIUS
                } else {
                    anchor.saturating_sub(EXCERPT_RADIUS)
                };
                let at = (edge + pick(word.len() + 2)).saturating_sub(word.len());
                if at + word.len() <= total {
                    text[at..at + word.len()].copy_from_slice(&word);
                }
            }
            let query: Vec<Vec<char>> = (0..1 + pick(4))
                .map(|_| vocab[pick(vocab.len())].chars().collect())
                .collect();
            check_v2(&text, &query, pick(200));
        }
    }

    #[test]
    fn v2_does_not_give_a_new_place_to_a_word_that_is_shown_or_can_be_grown_into() {
        // PR #12 리뷰(Opus) 반례: 출현마다 보임·늘리기·새 창을 차례로 보면, 비이의 앞 출현(2000)이 새 창을 받아
        // 디이가 빠졌다. 비이의 뒤 출현(5100)은 에이 창 안에 이미 보인다.
        let mut words = vec![
            (5000, "에이"),
            (2000, "비이"),
            (5100, "비이"),
            (8000, "씨이"),
            (9500, "씨이"),
            (6500, "디이"),
            (9900, "디이"),
        ];
        let text = placed(10_000, &words);
        let v2 = render(&text, "에이 비이 씨이 디이", 10, Excerpt::V2);
        for start in [4600, 6100, 7600] {
            assert!(v2.contains(&format!("[… {start}자째부터 …]")), "{v2}");
        }
        assert!(!v2.contains("[… 1600자째부터 …]"), "{v2}");
        assert!(
            v2.contains("3군데의 발췌다)") && !v2.contains(MISSED),
            "{v2}"
        );
        // 늘리기 판: 비이의 뒤 출현(5399)이 에이 창 끝에 걸치면 새 창 대신 에이 창을 늘린다.
        words[2] = (5399, "비이");
        let text = placed(10_000, &words);
        let v2 = render(&text, "에이 비이 씨이 디이", 10, Excerpt::V2);
        let grown: String = text.chars().skip(4600).take(801).collect();
        assert!(grown.ends_with("비이"));
        assert!(
            v2.contains(&format!("[… 4600자째부터 …]\n{grown}\n\n")),
            "{v2}"
        );
        for start in [6100, 7600] {
            assert!(v2.contains(&format!("[… {start}자째부터 …]")), "{v2}");
        }
        assert!(
            v2.contains("3군데의 발췌다)") && !v2.contains(MISSED),
            "{v2}"
        );
        // 보임이 늘리기보다 먼저다: 씨이(1399)는 맞닿은 두 창(에이 [600, 1400)·비이 [1400, 1900))의 이음매에
        // 걸쳐 이미 보인다. 창 둘에 걸쳐 늘리기로는 알 수 없으니, 보임을 먼저 보지 않으면 씨이의 다른 출현(5000)이
        // 마지막 자리를 받아 디이가 빠진다.
        let text = placed(
            10_000,
            &[
                (1000, "에이"),
                (1500, "비이"),
                (1399, "씨이"),
                (5000, "씨이"),
                (7000, "디이"),
                (9000, "디이"),
            ],
        );
        let v2 = render(&text, "에이 비이 씨이 디이", 10, Excerpt::V2);
        for start in [600, 6600] {
            assert!(v2.contains(&format!("[… {start}자째부터 …]")), "{v2}");
        }
        assert!(!v2.contains("[… 4600자째부터 …]"), "{v2}");
        assert!(
            v2.contains("2군데의 발췌다)") && !v2.contains(MISSED),
            "{v2}"
        );
    }

    #[test]
    fn v2_gives_no_place_to_a_word_already_shown_in_the_head() {
        // PR #10 리뷰(Opus) 반례: 머리는 앞부분에 이미 보인다. 첫 v2 는 머리·하나·두울 에 자리를 주고 세엣을 뺐다.
        let text = placed(
            10_000,
            &[
                (0, "머리"),
                (1000, "머리"),
                (3000, "하나"),
                (5000, "두울"),
                (7000, "세엣"),
            ],
        );
        let v2 = render(&text, "머리 하나 두울 세엣", 10, Excerpt::V2);
        for word in ["하나", "두울", "세엣"] {
            assert!(v2.contains(word), "{word}");
        }
        assert!(
            !v2.contains("[… 600자째부터 …]"),
            "머리 1000자째는 고르지 않는다"
        );
        assert!(!v2.contains(MISSED));
    }

    #[test]
    fn v2_prefers_rare_words_and_names_the_words_it_could_not_show() {
        // PR #10 리뷰(Sonnet) 반례: 낱말 넷, 셋째까지는 질의 순서로 자리를 받아 델타(유일한 자리)가 빠졌다.
        // 이제는 뒤쪽 출현이 적은 낱말(베타·감마·델타)이 먼저다. 자리가 셋이라 알파는 담지 못하고 머리말에 적는다.
        let text = placed(
            10_000,
            &[
                (1000, "알파"),
                (2000, "알파"),
                (3000, "알파"),
                (5000, "베타"),
                (7000, "감마"),
                (9000, "델타"),
            ],
        );
        let v2 = render(&text, "알파 베타 감마 델타", 10, Excerpt::V2);
        for word in ["베타", "감마", "델타"] {
            assert!(v2.contains(word), "{word}");
        }
        assert!(v2.contains(&format!("3군데의 발췌다 · {MISSED}: 알파)")));
        // 같은 낱말이 질의에 두 번 있어도 한 번만 센다.
        let twice = render(&text, "알파 베타 감마 델타 알파", 10, Excerpt::V2);
        assert!(twice.contains(&format!("{MISSED}: 알파)")));
        // 결정적이다.
        assert_eq!(v2, render(&text, "알파 베타 감마 델타", 10, Excerpt::V2));
        // v1 은 담지 못한 낱말을 적지 않는다(문구를 바꾸지 않는다).
        assert!(!render(&text, "알파 베타 감마 델타", 10, Excerpt::V1).contains(MISSED));
    }

    #[test]
    fn v2_counts_a_word_cut_by_the_head_as_a_later_place() {
        // 앞 10자 끝에 "알파"가 걸쳐 있다(9–10자째). v1 은 10자째부터 찾아 못 찾는다.
        let text = placed(2000, &[(9, "알파")]);
        let v1 = render(&text, "알파", 10, Excerpt::V1);
        assert!(v1.contains("그 뒤에는 질의 낱말이 없다"));
        // v2 는 9자째부터 찾고, 그 창은 낱말 첫 글자부터라 낱말을 다 보인다.
        let v2 = render(&text, "알파", 10, Excerpt::V2);
        assert!(v2.contains("[… 9자째부터 …]\n알파가"), "{v2}");
        assert!(!v2.contains(MISSED));
        // 앞부분 안에 다 든 낱말은 뒤쪽 출현이 아니다.
        let head = placed(2000, &[(8, "알파")]);
        assert!(render(&head, "알파", 10, Excerpt::V2).contains("찾지 못했다"));
    }

    #[test]
    fn like_compares_the_conditions_of_the_first_packets() {
        let first = serde_json::json!({
            "snapshot": "s1", "seed": 7, "max_chars": 20000, "excerpt": "v2",
            "topics_sha256": "t", "needs_sha256": "n", "depth": 10,
        });
        // 깊이·run 은 견주지 않는다(셋째 묶음은 `--depth 0`).
        let same = serde_json::json!({
            "snapshot": "s1", "seed": 7, "max_chars": 20000, "excerpt": "v2",
            "topics_sha256": "t", "needs_sha256": "n", "depth": 0,
        });
        assert!(like_mismatches(&first, &same).unwrap().is_empty());
        // `--needs` 를 빠뜨리고 기본 발췌 규칙이 달라진 셋째 묶음.
        let mut other = same.clone();
        other["needs_sha256"] = serde_json::Value::Null;
        other["excerpt"] = "v1".into();
        let found = like_mismatches(&first, &other).unwrap();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].starts_with("excerpt: 앞 \"v2\" · 지금 \"v1\""));
        assert!(found[1].starts_with("needs_sha256: 앞 \"n\" · 지금 null"));
        // 정보 요구를 쓰지 않은 두 묶음은 같다(둘 다 null).
        let mut no_needs = first.clone();
        no_needs["needs_sha256"] = serde_json::Value::Null;
        let mut also = same.clone();
        also["needs_sha256"] = serde_json::Value::Null;
        assert!(like_mismatches(&no_needs, &also).unwrap().is_empty());
        // 그 칸을 남기기 전의 pool.json 은 견줄 수 없다.
        // 나누기 한도는 한쪽에만 있으면 0 으로 본다.
        let mut split = same.clone();
        split["max_packet_chars"] = 150_000.into();
        let found = like_mismatches(&first, &split).unwrap();
        assert_eq!(found, ["max_packet_chars: 앞 0 · 지금 150000"]);
        let found = like_mismatches(&split, &same).unwrap();
        assert_eq!(found, ["max_packet_chars: 앞 150000 · 지금 0"]);
        assert!(like_mismatches(&split, &split).unwrap().is_empty());
        let mut zero = same.clone();
        zero["max_packet_chars"] = 0.into();
        assert!(like_mismatches(&first, &zero).unwrap().is_empty());
        let old = serde_json::json!({"snapshot": "s1", "seed": 7, "max_chars": 20000});
        let error = like_mismatches(&old, &same).unwrap_err().to_string();
        assert!(error.contains("excerpt 칸이 없다"), "{error}");
        assert_eq!(sha256_hex(b"").len(), 64);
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
