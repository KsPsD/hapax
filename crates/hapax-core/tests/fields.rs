//! 필드 규칙의 성질: I-9(줄마다 분석해 이은 토큰 열 = 글 전체 분석 토큰 열)와 I-1 의 일부(필드 길이 합 = 문서 길이).

use std::sync::OnceLock;

use hapax_core::analysis::{Analyzer, Arm, Token};
use hapax_core::fields::{FieldTokens, Layout};
use proptest::prelude::*;

fn analyzer(arm: Arm) -> &'static Analyzer {
    static ALL: OnceLock<Vec<Analyzer>> = OnceLock::new();
    let all = ALL.get_or_init(|| {
        Arm::ALL
            .iter()
            .map(|&a| Analyzer::new(a).unwrap())
            .collect()
    });
    &all[Arm::ALL.iter().position(|&a| a == arm).unwrap()]
}

/// 필드 토큰 열을 위치 순으로 합친다. 같은 위치의 토큰(M-mixed 원형과 첫 조각)은 한 줄 안에 있어 한 필드에 있고,
/// 필드 안에서는 줄 순서 그대로라 순서가 정해진다.
fn merged(fields: &FieldTokens) -> Vec<Token> {
    let mut cursors = vec![0usize; fields.fields.len()];
    let total: usize = fields.fields.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total);
    while out.len() < total {
        let (f, _) = fields
            .fields
            .iter()
            .enumerate()
            .filter_map(|(f, tokens)| tokens.get(cursors[f]).map(|t| (f, t.position)))
            .min_by_key(|&(f, position)| (position, f))
            .unwrap();
        out.push(fields.fields[f][cursors[f]].clone());
        cursors[f] += 1;
    }
    out
}

/// 줄 경계·마크다운 표지·긴 토큰·복합어·보이지 않는 글자를 섞은 조각.
fn piece() -> impl Strategy<Value = String> {
    prop::sample::select(vec![
        "무궁화",
        "꽃이",
        "피었습니다",
        "재무제표",
        "재무 제표",
        "수영장에선",
        "갔다",
        "형태소",
        "분석기는",
        "검색을",
        "大韓民國",
        "憲法",
        "Rust의",
        "BM25",
        "hapax",
        "ΣΟΦΟΣ",
        "Straße",
        "x",
        "42",
        "가a나",
        "\n",
        "\n",
        "\n",
        "\r\n",
        "\n\n",
        " ",
        " ",
        "\t",
        "# ",
        "## ",
        "#태그",
        "---",
        "===",
        "```",
        "~~~",
        "<!--",
        "-->",
        "- ",
        "> ",
        ".",
        ",",
        "?!",
        "ㆍ",
        "…",
        "😀",
        "\u{3164}",
        "\u{FE0F}",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "가가가가가가가가가가가가가가",
        "[[링크|표시]]",
        "https://example.com/a_b?c=d",
    ])
    .prop_map(str::to_owned)
}

fn text() -> impl Strategy<Value = String> {
    prop::collection::vec(piece(), 0..40).prop_map(|pieces| pieces.concat())
}

fn check(arm: Arm, text: &str) -> Result<(), TestCaseError> {
    let analyzer = analyzer(arm);
    let whole = analyzer.tokens(text).unwrap();
    // I-9: 줄마다 분석해 이은 열 = 전체 분석 열(단어·위치).
    let single = Layout::Single.tokens(analyzer, text).unwrap();
    prop_assert_eq!(&single.fields[0], &whole, "{} I-9 {:?}", arm.name(), text);
    for layout in [Layout::FirstLine, Layout::Note] {
        let fields = layout.tokens(analyzer, text).unwrap();
        // I-1 의 일부: Σ len_f = dl.
        let total: u32 = fields.lengths().iter().sum();
        prop_assert_eq!(total as usize, whole.len(), "{} {:?}", layout.name(), text);
        // 필드 열을 위치 순으로 합치면 문서 열이다.
        prop_assert_eq!(
            merged(&fields),
            whole.clone(),
            "{} {:?}",
            layout.name(),
            text
        );
    }
    Ok(())
}

// lindera(M·M-mixed)도 이 크기에서 느리지 않아(디버그 빌드 넷 합쳐 수 초) 사례 수를 줄이지 않는다.
proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn i9_ws(text in text()) {
        check(Arm::Ws, &text)?;
    }

    #[test]
    fn i9_g(text in text()) {
        check(Arm::G, &text)?;
    }

    #[test]
    fn i9_m(text in text()) {
        check(Arm::M, &text)?;
    }

    #[test]
    fn i9_m_mixed(text in text()) {
        check(Arm::MMixed, &text)?;
    }
}

/// 고정 글: 마크다운 노트 모양(front matter, 펜스, 헤딩, 복합어)에서 분석기 넷 모두 I-9 가 성립한다.
#[test]
fn i9_on_a_markdown_note() {
    let text = "노트 이름\n---\ntags: [검색, 색인]\n---\n# 무궁화 꽃이 피었습니다\n\n재무제표 분석\n===\n\n\
                ```rust\nfn main() { println!(\"BM25\"); }\n```\n## 수영장에선 갔다\n- 항목 [[링크|표시]]\r\n\
                <!-- 주석 -->\n끝 줄";
    for arm in Arm::ALL {
        check(arm, text).unwrap();
    }
}
