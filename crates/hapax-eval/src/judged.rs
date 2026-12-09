//! 판정 입력을 읽고, `hapax-bench judge` 출력 폴더끼리 판정 조건을 견준다(`disagree`·`median` 의 `--judged`).
//!
//! 잠금셋 판정(결정 017)은 판정자 A·B 의 판정을 합치고, 갈린 쌍만 셋째 판정자 C 가 다시 판정한다. 조건이 다른
//! 판정을 조용히 섞지 않게(결정 011) 합치기 전에 다음을 견준다.
//! - 모든 폴더: 사본·기준 지문·플래그·CLI 판·환경·발췌 규칙·묶음 나누기 한도(나뉜 판정과 안 나뉜 판정을 섞지 않는다).
//! - A·B: 같은 묶음이어야 한다. 묶음 `pool.json`·`pool.tsv` 의 sha256 과, 질의마다 판정자에게 준 글의 지문.
//! - C: 묶음이 다르다(갈린 쌍만 든 묶음). 대신 C 묶음의 `like`(`hapax-bench pool --like` 기록)가 A 의 묶음을
//!   가리켜야 한다.
//!
//! `summary.json` 의 칸 이름은 `hapax-bench judge` 가 쓰는 것이다. 그쪽 시험이 이 모듈로 판정 폴더를 읽어 고정한다.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::Digest as _;

use crate::trec::Qrels;

/// 판정 입력 하나: qrels 와 그 sha256, 판정 폴더로 받았으면 그 조건.
#[derive(Debug, Clone)]
pub struct Judged {
    /// 읽은 qrels 파일(판정 폴더면 그 `all.qrels`).
    pub qrels_path: PathBuf,
    pub qrels: Qrels,
    pub qrels_sha256: String,
    /// `--qrels` 로 받았으면 없다(조건을 견주지 못한다).
    pub condition: Option<Condition>,
}

/// 묶음 폴더 하나를 가리키는 지문(`pool.json`·`pool.tsv` 의 sha256).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Packets {
    pub pool_json_sha256: String,
    pub pool_tsv_sha256: String,
}

/// 판정 폴더 `summary.json` 의 판정 조건.
#[derive(Debug, Clone, Serialize)]
pub struct Condition {
    /// `--model` 로 준 이름.
    pub model: String,
    /// 실제 모델.
    pub models: Vec<String>,
    /// 판정 기준 지문.
    pub rubric: String,
    pub flags: String,
    pub cli_versions: Vec<String>,
    pub env: String,
    pub excerpt: String,
    /// 묶음 나누기 한도(`max_packet_chars`). 이 칸이 없는 요약은 나누기 전의 판정이라 0(나누지 않음)이다.
    pub max_packet_chars: usize,
    pub snapshot: Option<String>,
    pub pool_json_sha256: Option<String>,
    pub pool_tsv_sha256: String,
    /// 셋째 묶음이면 처음 묶음의 지문.
    pub like: Option<Packets>,
    /// 판정한 질의 수와 쌍 수, 판정하지 않은 질의 수.
    pub judged: usize,
    pub pending: usize,
    pub pairs: usize,
    /// 질의마다 판정자에게 준 글(기준 + 묶음)의 지문.
    #[serde(skip)]
    pub prompts: BTreeMap<String, String>,
}

/// `summary.json` 에 있어야 하는 칸. 하나라도 없으면 판정 조건 칸이 생기기 전의 폴더라 멈춘다.
const REQUIRED: [&str; 15] = [
    "model",
    "models",
    "rubric",
    "flags",
    "cli_versions",
    "env",
    "excerpt",
    "snapshot",
    "pool_json_sha256",
    "pool_tsv_sha256",
    "like",
    "judged",
    "pending",
    "pairs",
    "queries",
];

#[derive(Deserialize)]
struct SummaryFile {
    model: String,
    models: Vec<String>,
    rubric: String,
    flags: String,
    cli_versions: Vec<String>,
    env: String,
    excerpt: String,
    #[serde(default)]
    max_packet_chars: usize,
    snapshot: Option<String>,
    pool_json_sha256: Option<String>,
    pool_tsv_sha256: String,
    like: Option<Packets>,
    judged: usize,
    pending: usize,
    pairs: usize,
    queries: Vec<QueryFile>,
}

#[derive(Deserialize)]
struct QueryFile {
    qid: String,
    prompt: String,
}

/// qrels 파일 하나를 읽는다(조건 없음).
pub fn read_qrels(path: &Path) -> Result<Judged> {
    let bytes = fs::read(path).with_context(|| format!("{} 를 읽지 못했다", path.display()))?;
    let qrels = Qrels::parse(&bytes[..]).with_context(|| format!("qrels {}", path.display()))?;
    Ok(Judged {
        qrels_path: path.to_owned(),
        qrels,
        qrels_sha256: format!("{:x}", sha2::Sha256::digest(&bytes)),
        condition: None,
    })
}

/// `hapax-bench judge` 출력 폴더를 읽는다: `all.qrels` 와 `summary.json` 의 판정 조건.
///
/// `summary.json` 에 [`REQUIRED`] 칸이 없거나, `all.qrels` 의 쌍 수가 `summary.json` 과 다르면 오류다.
pub fn read_folder(dir: &Path) -> Result<Judged> {
    let summary_path = dir.join("summary.json");
    let text = fs::read_to_string(&summary_path)
        .with_context(|| format!("{} 를 읽지 못했다", summary_path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("{} 를 읽지 못했다", summary_path.display()))?;
    let missing: Vec<&str> = REQUIRED
        .iter()
        .copied()
        .filter(|key| value.get(key).is_none())
        .collect();
    ensure!(
        missing.is_empty(),
        "{} 에 판정 조건 칸 {} 이 없다 — 그 칸을 쓰기 전의 `hapax-bench judge` 가 만든 폴더라 조건을 견줄 수 없다. \
         같은 --packets·--model·같은 판의 claude 로 지금 judge 를 다시 돌리면(부를 질의가 없으면 부르지 않는다) \
         summary.json 을 다시 쓴다",
        summary_path.display(),
        missing.join("·")
    );
    let file: SummaryFile = serde_json::from_value(value)
        .with_context(|| format!("{} 의 판정 조건을 읽지 못했다", summary_path.display()))?;
    let mut judged = read_qrels(&dir.join("all.qrels"))?;
    let pairs: usize = judged.qrels.iter().map(|(_, docs)| docs.len()).sum();
    ensure!(
        pairs == file.pairs,
        "{}: all.qrels 의 쌍 {pairs}개가 summary.json 의 쌍 {}개와 다르다 — 두 파일이 한 요약에서 나오지 않았다",
        dir.display(),
        file.pairs
    );
    let mut prompts = BTreeMap::new();
    for query in file.queries {
        if prompts.insert(query.qid.clone(), query.prompt).is_some() {
            bail!(
                "{} 에 질의 {} 가 두 번 있다",
                summary_path.display(),
                query.qid
            );
        }
    }
    judged.condition = Some(Condition {
        model: file.model,
        models: file.models,
        rubric: file.rubric,
        flags: file.flags,
        cli_versions: file.cli_versions,
        env: file.env,
        excerpt: file.excerpt,
        max_packet_chars: file.max_packet_chars,
        snapshot: file.snapshot,
        pool_json_sha256: file.pool_json_sha256,
        pool_tsv_sha256: file.pool_tsv_sha256,
        like: file.like,
        judged: file.judged,
        pending: file.pending,
        pairs: file.pairs,
        prompts,
    });
    Ok(judged)
}

/// 모든 판정 폴더가 같아야 하는 칸 가운데 다른 것을 `칸: A 값 · B 값` 으로 모은다.
fn common_differences(a: &Condition, b: &Condition, la: &str, lb: &str) -> Vec<String> {
    let text = |value: &Option<String>| value.clone().unwrap_or_else(|| "(없음)".to_owned());
    let fields = [
        ("사본", text(&a.snapshot), text(&b.snapshot)),
        ("기준 지문", a.rubric.clone(), b.rubric.clone()),
        ("플래그", a.flags.clone(), b.flags.clone()),
        ("CLI 판", a.cli_versions.join("+"), b.cli_versions.join("+")),
        ("환경", a.env.clone(), b.env.clone()),
        ("발췌 규칙", a.excerpt.clone(), b.excerpt.clone()),
        (
            "묶음 나누기 한도(max_packet_chars)",
            a.max_packet_chars.to_string(),
            b.max_packet_chars.to_string(),
        ),
    ];
    fields
        .into_iter()
        .filter(|(_, x, y)| x != y)
        .map(|(name, x, y)| format!("{name}: {la} {x} · {lb} {y}"))
        .collect()
}

/// 두 판정(`roles` 는 오류 문구에 쓸 역할 이름, 예 `("A", "B")`)이 서로 다른 판정자의 것인지 본다. 실제 모델
/// (`models`, 비었으면 `--model` 이름)이 같거나 두 qrels 가 바이트까지 같으면(sha256) 멈춘다. 조건이 없는 입력
/// (`--qrels`)은 모델 칸이 없어 바이트만 견준다.
///
/// - A·B: 같은 폴더를 두 번 주면 갈린 쌍 0 으로 통과하고, 판정자 하나의 qrels 에 이중 판정을 확인했다는 기록이
///   붙는다(PR #10 재확인).
/// - (A,C)·(B,C): 셋째 판정자가 A(또는 B)와 같은 모델이면 갈린 쌍의 중앙값이 그쪽으로 기운다.
///
/// 같은 판정자의 재판정 일치도는 `agree` 로 잰다(결정 011).
pub fn check_two_judges(a: &Judged, b: &Judged, roles: (&str, &str)) -> Result<()> {
    let mut problems = Vec::new();
    if let (Some(ca), Some(cb)) = (&a.condition, &b.condition) {
        let (x, y) = if ca.models.is_empty() || cb.models.is_empty() {
            (vec![ca.model.clone()], vec![cb.model.clone()])
        } else {
            (ca.models.clone(), cb.models.clone())
        };
        if x == y {
            problems.push(format!("모델이 같다({})", x.join("+")));
        }
    }
    if a.qrels_sha256 == b.qrels_sha256 {
        problems.push(format!(
            "두 qrels 가 바이트까지 같다(sha256 {}…) — 같은 판정을 두 번 줬을 수 있다",
            &a.qrels_sha256[..a.qrels_sha256.len().min(12)]
        ));
    }
    ensure!(
        problems.is_empty(),
        "{}·{} 가 같은 판정자의 판정이다 — {}. 잠금셋은 서로 다른 판정자(A·B, 갈린 쌍의 셋째 C)의 판정을 합친다. \
         같은 판정자의 재판정 일치도는 `hapax-eval agree --qrels {} --qrels {}` 로 잰다",
        roles.0,
        roles.1,
        problems.join(" / "),
        a.qrels_path.display(),
        b.qrels_path.display()
    );
    Ok(())
}

/// 덜 판정한 질의(`pending`)가 있는 폴더를 본다. 모두 0 이면 `None`. 하나라도 있으면 `allow` 가 아닐 때 멈추고,
/// `allow` 면 폴더별 수(`A 1 · B 0`)를 돌려준다. 같은 질의를 A·B 모두 덜 판정했으면 쌍 집합이 같아 그 질의가 조용히
/// 평가에서 빠진다(PR #10 재확인, PR #4 의 실패 꼴). `--qrels` 로 받은 입력(조건 없음)은 세지 않는다.
///
/// 멈출 때 A·B(·C)의 조건·묶음 차이([`packet_differences`]·[`third_differences`], 질의별 지문은 빼고)가 있으면 `그
/// 전에:` 로 함께 적는다. 이 검사가 묶음 검사보다 앞이라, 다른 묶음(또는 다른 CLI 판)의 폴더를 잘못 골랐을 때
/// "마저 판정하라"만 보고 그 묶음대로 판정을 돌린 뒤에야 묶음 오류를 만나지 않게(PR #12 재확인).
pub fn check_pending(inputs: &[Judged], allow: bool) -> Result<Option<String>> {
    let counts: Vec<(&str, usize)> = inputs
        .iter()
        .zip(["A", "B", "C"])
        .filter_map(|(input, role)| input.condition.as_ref().map(|c| (role, c.pending)))
        .collect();
    if counts.iter().all(|&(_, pending)| pending == 0) {
        return Ok(None);
    }
    let list = counts
        .iter()
        .map(|(role, pending)| format!("{role} {pending}"))
        .collect::<Vec<_>>()
        .join(" · ");
    if allow {
        return Ok(Some(list));
    }
    let condition = |i: usize| inputs.get(i).and_then(|input| input.condition.as_ref());
    let mut found = Vec::new();
    if let (Some(a), Some(b)) = (condition(0), condition(1)) {
        let differences = packet_differences(a, b);
        if !differences.is_empty() {
            found.push(format!(
                "A·B 의 판정 조건이 다르다 — {}",
                differences.join(" / ")
            ));
        }
        if let Some(c) = condition(2) {
            let differences = third_differences(a, c);
            if !differences.is_empty() {
                found.push(format!(
                    "셋째 판정의 조건이 A 와 맞지 않는다 — {}",
                    differences.join(" / ")
                ));
            }
        }
    }
    let before = if found.is_empty() {
        String::new()
    } else {
        format!(
            " 그 전에: {}. 폴더를 잘못 골랐으면 마저 판정해도 합칠 수 없다.",
            found.join("; ")
        )
    };
    bail!(
        "덜 판정한 질의가 있다(pending: {list}) — 그 질의는 합친 판정에서 빠진다. 같은 judge 명령을 다시 돌려 \
         마저 판정하라(판정한 질의는 건너뛴다).{before} 일부만 합치려면 --allow-pending"
    )
}

/// A·B 의 조건 칸([`common_differences`])과 묶음(`pool.json`·`pool.tsv` sha256) 가운데 다른 것. 질의별 지문은 뺀다.
fn packet_differences(a: &Condition, b: &Condition) -> Vec<String> {
    let mut problems = common_differences(a, b, "A", "B");
    if a.pool_json_sha256 != b.pool_json_sha256 || a.pool_tsv_sha256 != b.pool_tsv_sha256 {
        problems.push("묶음(pool.json·pool.tsv sha256)이 다르다".to_owned());
    }
    problems
}

/// A·B 가 같은 묶음을 같은 조건으로 판정했는지 본다. 다른 칸을 모두 말하고 멈춘다. 한쪽에만 있는 질의가 있고 덜
/// 판정한 쪽이 있으면(`--allow-pending`) 폴더별 `pending` 수와 처방을 붙인다 — 묶음이 아니라 판정이 덜 끝난 것일
/// 수 있다.
pub fn check_same_packets(a: &Condition, b: &Condition) -> Result<()> {
    let mut problems = packet_differences(a, b);
    let qids: BTreeSet<&String> = a.prompts.keys().chain(b.prompts.keys()).collect();
    let differing: Vec<&String> = qids
        .into_iter()
        .filter(|qid| a.prompts.get(*qid) != b.prompts.get(*qid))
        .collect();
    if let Some(first) = differing.first() {
        let pending = if a.pending > 0 || b.pending > 0 {
            format!(
                " — 덜 판정한 질의가 있다(pending: A {} · B {}). 덜 판정한 쪽을 마저 판정하라. --allow-pending 은 \
                 A·B 가 같은 질의를 덜 판정했을 때만 합친다",
                a.pending, b.pending
            )
        } else {
            String::new()
        };
        problems.push(format!(
            "판정자에게 준 글의 지문이 다르거나 한쪽에만 있는 질의 {}개(예: {first}){pending}",
            differing.len()
        ));
    }
    ensure!(
        problems.is_empty(),
        "A·B 의 판정 조건이 다르다 — {}",
        problems.join(" / ")
    );
    Ok(())
}

/// 셋째 판정(C)이 A 와 같은 조건이고, C 의 묶음이 `pool --like` 로 A 의 묶음을 가리키는지 본다. 묶음 지문은
/// 견주지 않는다(C 는 갈린 쌍만 든 다른 묶음이다). 다른 칸을 모두 말하고 멈춘다.
pub fn check_third(a: &Condition, c: &Condition) -> Result<()> {
    let problems = third_differences(a, c);
    ensure!(
        problems.is_empty(),
        "셋째 판정의 조건이 A 와 맞지 않는다 — {}",
        problems.join(" / ")
    );
    Ok(())
}

/// 셋째 판정(C)의 조건 칸 가운데 A 와 다른 것과, C 의 묶음 `like` 가 A 의 묶음을 가리키지 않는 것.
fn third_differences(a: &Condition, c: &Condition) -> Vec<String> {
    let mut problems = common_differences(a, c, "A", "C");
    let first = a.pool_json_sha256.as_ref().map(|json| Packets {
        pool_json_sha256: json.clone(),
        pool_tsv_sha256: a.pool_tsv_sha256.clone(),
    });
    match (&c.like, first) {
        (_, None) => problems.push(
            "A 의 묶음에 pool.json 이 없어 셋째 묶음이 그것을 가리키는지 알 수 없다".to_owned(),
        ),
        (None, Some(_)) => problems.push(
            "셋째 묶음에 like 기록이 없다 — `hapax-bench pool --like <A 의 묶음 폴더>` 로 만들어라"
                .to_owned(),
        ),
        (Some(like), Some(first)) if *like != first => problems.push(
            "셋째 묶음의 like 가 A 의 묶음(pool.json·pool.tsv sha256)을 가리키지 않는다".to_owned(),
        ),
        _ => {}
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    fn condition() -> Condition {
        Condition {
            model: "opus".into(),
            models: vec!["m-a".into()],
            rubric: "r".into(),
            flags: "f".into(),
            cli_versions: vec!["1.0".into()],
            env: "allowlist".into(),
            excerpt: "v2".into(),
            max_packet_chars: 0,
            snapshot: Some("s".into()),
            pool_json_sha256: Some("pj".into()),
            pool_tsv_sha256: "pt".into(),
            like: None,
            judged: 2,
            pending: 0,
            pairs: 3,
            prompts: [("q1".into(), "p1".into()), ("q2".into(), "p2".into())].into(),
        }
    }

    #[test]
    fn same_packets_need_the_same_condition_and_prompts() {
        let a = condition();
        // 모델은 달라도 된다(판정자 둘).
        let b = Condition {
            model: "haiku".into(),
            models: vec!["m-b".into()],
            ..condition()
        };
        check_same_packets(&a, &b).unwrap();
        let mut b2 = b.clone();
        b2.env = "inherit".into();
        b2.cli_versions = vec!["2.0".into()];
        b2.prompts.insert("q2".into(), "other".into());
        let error = check_same_packets(&a, &b2).unwrap_err().to_string();
        assert!(error.contains("CLI 판: A 1.0 · B 2.0"), "{error}");
        assert!(error.contains("환경: A allowlist · B inherit"), "{error}");
        assert!(error.contains("질의 1개(예: q2)"), "{error}");
        let mut b3 = b.clone();
        b3.pool_tsv_sha256 = "x".into();
        b3.prompts.remove("q1");
        let error = check_same_packets(&a, &b3).unwrap_err().to_string();
        assert!(
            error.contains("묶음(pool.json·pool.tsv sha256)이 다르다"),
            "{error}"
        );
        assert!(error.contains("한쪽에만 있는 질의 1개(예: q1)"), "{error}");
        // 나뉜 판정과 안 나뉜 판정은 섞지 않는다(셋째 판정도 같은 한도여야 한다).
        let split = Condition {
            max_packet_chars: 150_000,
            ..b.clone()
        };
        let error = check_same_packets(&a, &split).unwrap_err().to_string();
        assert!(
            error.contains("묶음 나누기 한도(max_packet_chars): A 0 · B 150000"),
            "{error}"
        );
        let third = Condition {
            like: Some(Packets {
                pool_json_sha256: "pj".into(),
                pool_tsv_sha256: "pt".into(),
            }),
            ..split
        };
        let error = check_third(&a, &third).unwrap_err().to_string();
        assert!(error.contains("A 0 · C 150000"), "{error}");
    }

    fn judged(condition: Condition, sha: &str) -> Judged {
        Judged {
            qrels_path: PathBuf::from(format!("{}/all.qrels", condition.model)),
            qrels: Qrels::parse(&b"q1 0 a 1\n"[..]).unwrap(),
            qrels_sha256: sha.to_owned(),
            condition: Some(condition),
        }
    }

    const AB: (&str, &str) = ("A", "B");

    #[test]
    fn a_and_b_must_be_different_judges() {
        let a = judged(condition(), "sha-a");
        let b = judged(
            Condition {
                model: "haiku".into(),
                models: vec!["m-b".into()],
                ..condition()
            },
            "sha-b",
        );
        check_two_judges(&a, &b, AB).unwrap();
        // PR #10 재확인 반례: 같은 폴더를 A·B 로 두 번 줬다.
        let error = check_two_judges(&a, &a, AB).unwrap_err().to_string();
        assert!(error.contains("모델이 같다(m-a)"), "{error}");
        assert!(error.contains("바이트까지 같다(sha256 sha-a…)"), "{error}");
        assert!(
            error.contains("`hapax-eval agree --qrels opus/all.qrels --qrels opus/all.qrels`"),
            "{error}"
        );
        // `--model` 이름이 달라도 실제 모델이 같으면 같은 판정자다(같은 모델의 재판정).
        let again = judged(
            Condition {
                model: "claude-opus".into(),
                ..condition()
            },
            "sha-c",
        );
        let error = check_two_judges(&a, &again, AB).unwrap_err().to_string();
        assert!(
            error.contains("모델이 같다") && !error.contains("바이트"),
            "{error}"
        );
        // 실제 모델을 모르면 `--model` 이름으로 견준다.
        let unknown = |model: &str, sha: &str| {
            judged(
                Condition {
                    model: model.into(),
                    models: Vec::new(),
                    ..condition()
                },
                sha,
            )
        };
        check_two_judges(&unknown("opus", "x"), &unknown("haiku", "y"), AB).unwrap();
        assert!(check_two_judges(&unknown("opus", "x"), &unknown("opus", "y"), AB).is_err());
        // 조건이 없는 qrels(`--qrels`)는 바이트만 견준다.
        let bare = |sha: &str| Judged {
            condition: None,
            ..judged(condition(), sha)
        };
        check_two_judges(&bare("x"), &bare("y"), AB).unwrap();
        assert!(check_two_judges(&bare("x"), &bare("x"), AB).is_err());
    }

    #[test]
    fn pending_queries_stop_unless_allowed() {
        let with = |pending: usize| {
            judged(
                Condition {
                    pending,
                    ..condition()
                },
                "s",
            )
        };
        assert_eq!(check_pending(&[with(0), with(0)], false).unwrap(), None);
        assert_eq!(check_pending(&[with(0), with(0)], true).unwrap(), None);
        // PR #10 재확인 반례: A·B 가 같은 질의 하나를 덜 판정했다(pending 1·1).
        let error = check_pending(&[with(1), with(1)], false)
            .unwrap_err()
            .to_string();
        assert!(error.contains("pending: A 1 · B 1"), "{error}");
        assert!(error.contains("--allow-pending"), "{error}");
        // 셋째 판정도 센다. 허용하면 폴더별 수를 돌려준다.
        let inputs = [with(0), with(0), with(2)];
        assert!(check_pending(&inputs, false).is_err());
        assert_eq!(
            check_pending(&inputs, true).unwrap().as_deref(),
            Some("A 0 · B 0 · C 2")
        );
    }

    #[test]
    fn third_must_point_to_the_first_packets() {
        let a = condition();
        let packets = Packets {
            pool_json_sha256: "pj".into(),
            pool_tsv_sha256: "pt".into(),
        };
        // 묶음 지문(질의별 글)은 견주지 않는다.
        let c = Condition {
            model: "fable".into(),
            pool_json_sha256: Some("cj".into()),
            pool_tsv_sha256: "ct".into(),
            like: Some(packets.clone()),
            prompts: [("q1".into(), "c1".into())].into(),
            ..condition()
        };
        check_third(&a, &c).unwrap();
        let error = check_third(
            &a,
            &Condition {
                like: None,
                ..c.clone()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("like 기록이 없다"), "{error}");
        let wrong = Packets {
            pool_tsv_sha256: "other".into(),
            ..packets
        };
        let error = check_third(
            &a,
            &Condition {
                like: Some(wrong),
                excerpt: "v1".into(),
                ..c.clone()
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("가리키지 않는다"), "{error}");
        assert!(error.contains("발췌 규칙: A v2 · C v1"), "{error}");
        let error = check_third(
            &Condition {
                pool_json_sha256: None,
                ..a
            },
            &c,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("pool.json 이 없어"), "{error}");
    }

    #[test]
    fn folders_without_condition_fields_are_refused() {
        let dir = std::env::temp_dir().join(format!("hapax-judged-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("all.qrels"), "q1 0 a 1\nq1 0 b 0\n").unwrap();
        // 환경·발췌 규칙·묶음 칸이 생기기 전의 요약.
        fs::write(
            dir.join("summary.json"),
            r#"{"model":"opus","rubric":"r","flags":"f","cli_versions":["1"],"models":["m"],"snapshot":null,"judged":1,"pending":0,"pairs":2,"queries":[]}"#,
        )
        .unwrap();
        let error = format!("{:#}", read_folder(&dir).unwrap_err());
        assert!(
            error
                .contains("판정 조건 칸 env·excerpt·pool_json_sha256·pool_tsv_sha256·like 이 없다"),
            "{error}"
        );
        // 칸이 다 있으면 읽는다. all.qrels 와 쌍 수가 다르면 멈춘다.
        let full = r#"{"model":"opus","rubric":"r","flags":"f","cli_versions":["1"],"models":["m"],"env":"allowlist","excerpt":"v2","snapshot":"s","pool_json_sha256":null,"pool_tsv_sha256":"t","like":null,"judged":1,"pending":0,"pairs":2,"queries":[{"qid":"q1","prompt":"p"}]}"#;
        fs::write(dir.join("summary.json"), full).unwrap();
        let judged = read_folder(&dir).unwrap();
        let condition = judged.condition.unwrap();
        assert_eq!(
            (condition.pairs, condition.prompts["q1"].as_str()),
            (2, "p")
        );
        assert_eq!(
            condition.max_packet_chars, 0,
            "칸이 없으면 나누지 않은 판정"
        );
        let split = full.replacen(
            r#""excerpt":"v2""#,
            r#""excerpt":"v2","max_packet_chars":60000"#,
            1,
        );
        fs::write(dir.join("summary.json"), split).unwrap();
        assert_eq!(
            read_folder(&dir)
                .unwrap()
                .condition
                .unwrap()
                .max_packet_chars,
            60_000
        );
        fs::write(dir.join("summary.json"), full).unwrap();
        assert_eq!(judged.qrels_sha256.len(), 64);
        fs::write(dir.join("all.qrels"), "q1 0 a 1\n").unwrap();
        let error = format!("{:#}", read_folder(&dir).unwrap_err());
        assert!(
            error.contains("쌍 1개가 summary.json 의 쌍 2개와 다르다"),
            "{error}"
        );
        // qrels 파일만 받으면 조건이 없다.
        assert!(
            read_qrels(&dir.join("all.qrels"))
                .unwrap()
                .condition
                .is_none()
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
