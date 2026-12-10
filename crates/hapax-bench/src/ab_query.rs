//! b-mcp 검색 질의의 꼴(결정 022). 022 의 쟁점은 "M-mixed 가 함께 남기는 질문 어미 원형이 질의 단어가 되는가"다.
//! 그래서 표면 글자가 아니라 서버(`hapax mcp`, 팔 m-mixed)와 같은 분석기로 잰다.
//!
//! - **규칙 `f`(문장형)**: `Analyzer::new(Arm::MMixed).terms(q)` 에는 있고 `Analyzer::new(Arm::M).terms(q)` 에는 없는
//!   단어(M-mixed 가 더한 원형) 가운데, ko-dic 품사 태그의 끝 형태소가
//!   - 종결 어미(EF)이거나([`SentenceBranch::Ef`]),
//!   - 연결 어미(EC)이면서 원형이 의문 어미([`QUESTION_ORIGIN_ENDINGS`])로 끝나는 것([`SentenceBranch::EcQuestion`])
//!
//!   이 하나라도 있으면 문장형이다. ko-dic 은 의문 어미 `-ㄴ가요`·`-ㄴ가` 를 EC 로 단다(`인가요` VCP+EC, `건가요`
//!   NNB+VCP+EC). EF 만 보면 022 가 든 `인가요` 를 놓친다. EC 를 다 받으면 `-고`·`-어서` 같은 이음 꼴까지 문장형이 되므로
//!   EC 는 의문 어미로 끝나는 것만 받는다. 어간 + 선어말 어미 원형(`갔` VV+EP)·체언 + 조사 원형(`누가` NP+JKS)·복합
//!   명사(`무궁화` NNG)는 문장형이 아니다.
//! - 질의는 서버처럼 그대로 분석한다(NFC 로 바꾸지 않는다 — 서버도 바꾸지 않는다).
//! - 품사는 [`Morph::mixed_pieces_tagged`](M-mixed 와 같은 조각 열에 붙인 태그)에서 꺼낸다.

use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::Result;
use hapax_core::analysis::{Analyzer, Arm, Morph};
use serde::Serialize;
use unicode_normalization::UnicodeNormalization as _;

/// EC 원형을 문장형으로 받는 의문 어미(끝 글자). `ㅂ`·`ㄴ` 으로 시작하는 것은 앞 음절의 받침이다(`ㅂ니까` = `입니까`·
/// `합니까`, `ㄴ가` = `인가`·`건가`·`는가`). 조정자가 준 대안 목록에 `ㄴ가`·`ㄴ가요` 를 더했다(`건가요` 를 받으려고).
pub const QUESTION_ORIGIN_ENDINGS: [&str; 13] = [
    "인가",
    "인가요",
    "ㄴ가",
    "ㄴ가요",
    "나요",
    "까",
    "까요",
    "ㅂ니까",
    "습니까",
    "는가",
    "는지",
    "죠",
    "냐",
];

/// M-mixed 가 더한 원형 하나와 그 품사 태그(같은 글자가 여러 태그로 나오면 모두, 이름순).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Added {
    pub term: String,
    pub tags: Vec<String>,
}

impl Added {
    /// `queries.tsv` 칸: `단어/태그`(태그가 여럿이면 `|` 로 잇는다, 모르면 `?`).
    pub fn label(&self) -> String {
        let tags = if self.tags.is_empty() {
            "?".to_owned()
        } else {
            self.tags.join("|")
        };
        format!("{}/{tags}", self.term)
    }
}

/// 규칙 `f` 에 맞은 갈래.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SentenceBranch {
    /// 끝 형태소가 종결 어미(EF).
    Ef,
    /// 끝 형태소가 연결 어미(EC)이고 원형이 의문 어미로 끝난다.
    EcQuestion,
}

impl SentenceBranch {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ef => "ef",
            Self::EcQuestion => "ec_question",
        }
    }
}

/// 질의 하나를 분석한 것.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueryAnalysis {
    /// M-mixed 가 더한 원형(나온 순서, 겹친 것은 한 번).
    pub added: Vec<Added>,
    /// 규칙 `f` 에 맞은 갈래(EF 가 먼저). None 이면 문장형이 아니다.
    pub sentence: Option<SentenceBranch>,
}

/// 원형 하나가 규칙 `f` 의 어느 갈래에 맞는가.
pub fn sentence_branch(term: &str, tag: &str) -> Option<SentenceBranch> {
    match tag.rsplit('+').next() {
        Some("EF") => Some(SentenceBranch::Ef),
        Some("EC") if ends_with_question(term) => Some(SentenceBranch::EcQuestion),
        _ => None,
    }
}

/// 원형이 [`QUESTION_ORIGIN_ENDINGS`] 가운데 하나로 끝나는가(자모로 풀어 견준다 — 받침 `ㅂ`·`ㄴ` 을 맞추려고).
pub fn ends_with_question(term: &str) -> bool {
    let term: String = term.nfd().collect();
    QUESTION_ORIGIN_ENDINGS.iter().any(|ending| {
        // 호환 자모 ㅂ·ㄴ 을 받침 자모로 바꾼 뒤 NFD 로 푼다.
        let ending: String = ending
            .replace('ㅂ', "\u{11B8}")
            .replace('ㄴ', "\u{11AB}")
            .nfd()
            .collect();
        term.ends_with(&ending)
    })
}

/// hapax-core 의 소문자 규칙(ASCII 만이면 ASCII 소문자, 아니면 글자마다 `char::to_lowercase`). 조각 글자를
/// [`Analyzer::terms`] 의 단어와 맞추는 데만 쓴다.
fn lowercase(text: &str) -> String {
    if text.is_ascii() {
        text.to_ascii_lowercase()
    } else {
        text.chars().flat_map(char::to_lowercase).collect()
    }
}

/// 질의 분석기(ko-dic 사전을 세 번 싣는다 — M, M-mixed, 태그용 M-mixed 조각).
pub struct QueryAnalyzer {
    m: Analyzer,
    mixed: Analyzer,
    morph: Morph,
}

impl QueryAnalyzer {
    pub fn new() -> Result<Self> {
        Ok(Self {
            m: Analyzer::new(Arm::M)?,
            mixed: Analyzer::new(Arm::MMixed)?,
            // `Analyzer::new(Arm::MMixed)` 와 같은 설정(구두점을 버린다).
            morph: Morph::mixed(true)?,
        })
    }

    pub fn analyze(&self, query: &str) -> Result<QueryAnalysis> {
        let m: HashSet<String> = self.m.terms(query)?.into_iter().collect();
        let mut tags: HashMap<String, BTreeSet<String>> = HashMap::new();
        for (piece, tag) in self.morph.mixed_pieces_tagged(query)? {
            tags.entry(lowercase(&piece.text)).or_default().insert(tag);
        }
        let mut seen = HashSet::new();
        let mut added = Vec::new();
        for term in self.mixed.terms(query)? {
            if m.contains(&term) || !seen.insert(term.clone()) {
                continue;
            }
            let tags = tags
                .get(&term)
                .map(|tags| tags.iter().cloned().collect())
                .unwrap_or_default();
            added.push(Added { term, tags });
        }
        let sentence = added
            .iter()
            .flat_map(|a| a.tags.iter().map(|tag| sentence_branch(&a.term, tag)))
            .flatten()
            .min();
        Ok(QueryAnalysis { added, sentence })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 리뷰 두 표의 합성 질의. `인가요`·`인가`·`건가요` 원형은 문장형이고, 키워드 나열·영어 나열·어간 + 선어말 원형
    /// (`갔`·`했`·`바꿨`·`였`)·체언 + 조사 원형(`누가`)은 아니다.
    #[test]
    fn analyzer_rule_catches_question_originals_only() {
        let analyzer = QueryAnalyzer::new().unwrap();
        let check = |query: &str| analyzer.analyze(query).unwrap();
        for (query, added, branch) in [
            (
                "검색 평가 방법은 무엇인가요",
                &["인가요/VCP+EC"][..],
                Some(SentenceBranch::EcQuestion),
            ),
            (
                "판정자는 누구인가요",
                &["인가요/VCP+EC"],
                Some(SentenceBranch::EcQuestion),
            ),
            (
                "검색 도구는 무엇인가요",
                &["인가요/VCP+EC"],
                Some(SentenceBranch::EcQuestion),
            ),
            (
                "이 결정의 이유는 무엇인가",
                &["인가/VCP+EC"],
                Some(SentenceBranch::EcQuestion),
            ),
            (
                "배포 절차가 어떻게 되는 건가요",
                &["건가요/NNB+VCP+EC"],
                Some(SentenceBranch::EcQuestion),
            ),
            ("부산 여행 언제 갔나요", &["갔/VV+EP"], None),
            (
                "평가셋 판정은 누가 했습니까",
                &["누가/NP+JKS", "했/VV+EP"],
                None,
            ),
            ("기본 팔을 왜 바꿨는지", &["바꿨/VV+EP"], None),
            ("회의는 언제였죠", &["였/VCP+EP"], None),
            ("색인 언제 갱신되죠", &[], None),
            ("예산을 누가 정했어", &["누가/NP+JKS", "정했/VV+EP"], None),
            ("평가 질의 출처 어떻게 정했는지 기록", &["정했/VV+EP"], None),
            ("검색 엔진 평가 질의 출처 판정자", &[], None),
            ("검색 엔진 프로젝트 평가 질의 출처 판정자", &[], None),
            (
                "search engine evaluation queries source relevance judges",
                &[],
                None,
            ),
            ("how did we decide the default arm", &[], None),
            ("무궁화", &["무궁화/NNG"], None),
        ] {
            let analysis = check(query);
            let labels: Vec<String> = analysis.added.iter().map(Added::label).collect();
            assert_eq!(labels, added, "{query}");
            assert_eq!(analysis.sentence, branch, "{query}");
        }
    }

    #[test]
    fn sentence_branch_reads_the_last_morpheme() {
        assert_eq!(
            sentence_branch("입니다", "VCP+EF"),
            Some(SentenceBranch::Ef)
        );
        assert_eq!(
            sentence_branch("했습니까", "VV+EP+EF"),
            Some(SentenceBranch::Ef)
        );
        assert_eq!(
            sentence_branch("인가요", "VCP+EC"),
            Some(SentenceBranch::EcQuestion)
        );
        // 의문 어미가 아닌 이음 꼴, 선어말 어미, 조사, 명사는 아니다.
        assert_eq!(sentence_branch("하고", "VV+EC"), None);
        assert_eq!(sentence_branch("갔", "VV+EP"), None);
        assert_eq!(sentence_branch("누가", "NP+JKS"), None);
        assert_eq!(sentence_branch("인가", "NNG"), None);
        // 받침 자모 꼴: `ㅂ니까` 는 `입니까`, `ㄴ가` 는 `건가` 를 받는다. 받침이 없으면 아니다.
        for term in ["입니까", "합니까", "건가", "건가요", "는가", "샀냐", "되죠"]
        {
            assert!(ends_with_question(term), "{term}");
        }
        for term in ["가요", "인지", "하고", "갔"] {
            assert!(!ends_with_question(term), "{term}");
        }
        // NFD 로 적혀도 같다.
        let nfd: String = "인가요".nfd().collect();
        assert!(ends_with_question(&nfd));
    }
}
