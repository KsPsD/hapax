//! 출력 쪽 비밀 줄 판정. core 의 [`looks_secret`](줄 하나만 본다) 위에 줄 문맥을 더 본다.
//!
//! core 판정은 평가 말뭉치의 지문에 묶여 있어 그대로 둔다. 이 판정은 CLI 가 세 곳에 같이 쓴다.
//!
//! - snippet 창: 비밀 줄은 창에 넣지 않는다. 값을 가리지(mask) 않는다. snippet 은 늘 원본 `[s, e)` 이기 때문이다.
//! - 헤딩 경로: 비밀 줄은 헤딩으로 쓰지 않는다.
//! - 색인 글: `note_text` 결과에서 이 판정에 걸린 줄을 더 뺀다. snippet 에서 숨긴 줄의 낱말은 색인에도 없으므로
//!   비밀 값으로 질의해 "있다"를 알아낼 수 없다.
//!
//! 세 곳 모두 같은 줄 목록(파일 이름 한 줄 + 본문 줄)에서 판정한다. 그래서 문맥이 어긋나지 않는다. 파일 이름 줄
//! 자체에는 core 판정만 건다. 이름은 hit 의 `path` 로 어차피 나가므로 색인에서 빼도 막는 것이 없고, 이름으로 찾지
//! 못하게 될 뿐이다(긴 날짜·번호가 붙은 이름은 맨 값 규칙에 걸린다). 문맥(라벨)으로는 그대로 쓴다.
//!
//! # 규칙
//!
//! 줄 `i` 는 다음 가운데 하나면 비밀이다. 연속 토큰은 ASCII 영숫자·`_-+/=.%` 가 이어진 것이다(`%` 는 URL 인코딩 값).
//!
//! 1. core [`looks_secret`].
//! 2. 같은 줄: 열쇠 낱말([`KEYS`])이 있고, 숫자와 영문자가 섞인 20자 이상 연속 토큰이 있다.
//! 3. 맨 값 줄: 앞뒤 공백·따옴표·백틱을 뗀 줄 전체가 연속 토큰 하나이고, 20자 이상이며, 숫자와 영문자가 섞였다.
//!    줄 머리의 마크다운 기호(`#`·`>`·목록 기호 `- `·`* `·`+ `)도 먼저 뗀다(헤딩이나 목록 항목인 값). 커밋 해시만
//!    있는 줄도 여기에 걸린다.
//! 4. 문맥: 위로 3줄 안에서 빈 줄·코드 펜스 줄을 건너뛴 가장 가까운 줄이 라벨(열쇠 낱말이 있거나 `:` 로 끝난다)이고,
//!    이 줄에 20자 이상 연속 토큰이 있다. 숫자·영문자 혼합은 요구하지 않는다.
//! 5. 고엔트로피 토큰: 32자 이상 연속 토큰이 줄(앞뒤 공백 제외)의 70% 이상을 차지하고, 문자 부류(대문자·소문자·
//!    숫자·기호) 3개 이상이며, 글자당 Shannon 엔트로피가 3.5 bit 이상이다.
//!
//! 넉넉하게 잡는 쪽이다. 평범한 줄이 걸리면 그 줄이 snippet 과 색인에서 빠질 뿐이다.
//!
//! # 한계
//!
//! 줄 단위 판정이다. 여러 줄에 걸친 값(PEM 본문, 줄 바꿈된 JWT)과 라벨에서 3줄 넘게 떨어진 값은 못 잡는다.
//! 파일 이름(hit 의 `path`)에 든 토큰은 막지 않는다.

use std::path::Path;

use hapax_core::corpus::{Filter, looks_secret};

/// 이 판정의 판. 규칙을 바꾸면(결과가 달라지면) 올린다. manifest 에 적고, 다르면 색인이 낡았다고 본다.
pub const SECRET_RULES_REVISION: u32 = 2;

/// 열쇠 낱말(소문자). core 의 접두·낱말에 더해 `bearer`·`authorization`·`passphrase`·`private key`·
/// `client key`·`키` 를 넣는다.
pub const KEYS: [&str; 25] = [
    "ghp_",
    "gho_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "sk-ant-",
    "sk-proj-",
    "akia",
    "aiza",
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "access_key",
    "credential",
    "비밀번호",
    "토큰",
    "bearer",
    "authorization",
    "passphrase",
    "private key",
    "client key",
    "키",
];

/// 문맥 규칙이 위로 보는 줄 수.
const CONTEXT_LINES: usize = 3;

fn token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_-+/=.%".contains(&b)
}

/// 줄의 연속 토큰들(바이트 범위). ASCII 가 아닌 글자의 바이트는 모두 0x80 이상이라 연속을 끊는다.
fn runs(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !(c.is_ascii() && token_byte(c as u8)))
        .filter(|run| !run.is_empty())
}

fn mixed(run: &str) -> bool {
    let b = run.as_bytes();
    b.iter().any(u8::is_ascii_digit) && b.iter().any(u8::is_ascii_alphabetic)
}

fn has_key(line: &str) -> bool {
    let lower = line.to_lowercase();
    KEYS.iter().any(|k| lower.contains(k))
}

fn is_label(line: &str) -> bool {
    let end = line.trim_end();
    end.ends_with(':') || end.ends_with('：') || has_key(line)
}

/// 문맥 규칙에서 건너뛰는 줄: 빈 줄과 코드 펜스 줄.
fn skippable(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with("```") || t.starts_with("~~~")
}

/// 줄 머리의 마크다운 기호(헤딩 `#`, 인용 `>`, 목록 `- `·`* `·`+ `)를 뗀다.
fn strip_block_markers(line: &str) -> &str {
    let mut rest = line.trim();
    loop {
        let next = rest.trim_start_matches(['#', '>']).trim_start();
        let next = ["- ", "* ", "+ "]
            .iter()
            .find_map(|m| next.strip_prefix(m))
            .unwrap_or(next)
            .trim_start();
        if next.len() == rest.len() {
            return rest;
        }
        rest = next;
    }
}

fn bare_value(line: &str) -> bool {
    let value = strip_block_markers(line)
        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
        .trim();
    value.len() >= 20 && value.bytes().all(token_byte) && mixed(value)
}

fn entropy_bits(run: &str) -> f64 {
    let mut counts = [0u32; 128];
    for b in run.bytes() {
        counts[usize::from(b & 0x7f)] += 1;
    }
    let n = run.len() as f64;
    counts
        .iter()
        .filter(|&&c| c > 0)
        .map(|&c| {
            let p = f64::from(c) / n;
            -p * p.log2()
        })
        .sum()
}

fn high_entropy(line: &str, run: &str) -> bool {
    let total = line.trim().chars().count();
    if run.len() < 32 || run.len() * 10 < total * 7 {
        return false;
    }
    let b = run.as_bytes();
    let classes = [
        b.iter().any(u8::is_ascii_uppercase),
        b.iter().any(u8::is_ascii_lowercase),
        b.iter().any(u8::is_ascii_digit),
        b.iter().any(|c| !c.is_ascii_alphanumeric()),
    ];
    classes.iter().filter(|&&x| x).count() >= 3 && entropy_bits(run) >= 3.5
}

/// 줄마다 비밀인가(문맥 포함).
pub fn flags(lines: &[&str]) -> Vec<bool> {
    (0..lines.len()).map(|i| secret_at(lines, i)).collect()
}

fn secret_at(lines: &[&str], i: usize) -> bool {
    let line = lines[i];
    if looks_secret(line) {
        return true;
    }
    // 나머지 규칙은 모두 20자 이상 연속 토큰이 있어야 한다.
    let long: Vec<&str> = runs(line).filter(|run| run.len() >= 20).collect();
    if long.is_empty() {
        return false;
    }
    if long.iter().any(|run| mixed(run)) && has_key(line) {
        return true;
    }
    if bare_value(line) || long.iter().any(|run| high_entropy(line, run)) {
        return true;
    }
    lines[i.saturating_sub(CONTEXT_LINES)..i]
        .iter()
        .rev()
        .find(|above| !skippable(above))
        .is_some_and(|above| is_label(above))
}

/// 파일 이름 줄(확장자 뺀 이름). core `note_text` 가 색인 글 앞에 붙이는 것과 같다.
pub fn title(file: &Path) -> String {
    file.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// 색인할 글: core `note_text` 의 규칙(제외·BOM·제목 줄·core 비밀 줄)에 이 판정을 더한다. 내용 제외 규칙에 걸리면
/// `None`, 아니면 (글, core 판정이 뺀 줄 수, 이 판정이 더 뺀 줄 수).
///
/// `note_text` 를 부르지 않고 한 번에 만든다(줄을 두 번 나누고 판정하지 않게). 제외는 같은 조건의
/// `Filter::excluded_by_content` 로 보고, core 판정에 걸리는 줄은 모두 이 판정에도 걸리므로 결과가 같다.
pub fn index_text(filter: &Filter, file: &Path, body: &str) -> Option<(String, usize, usize)> {
    if filter.excluded_by_content(file, body.as_bytes()) {
        return None;
    }
    let body = body.strip_prefix('\u{feff}').unwrap_or(body);
    let text = format!("{}\n{body}", title(file));
    let lines: Vec<&str> = text.lines().collect();
    let mut secret = flags(&lines);
    // 파일 이름 줄에는 core 판정만 건다(모듈 설명).
    secret[0] = looks_secret(lines[0]);
    let mut kept = Vec::with_capacity(lines.len());
    let (mut core, mut extra) = (0usize, 0usize);
    for (line, &s) in lines.iter().zip(&secret) {
        if !s {
            kept.push(*line);
        } else if looks_secret(line) {
            core += 1;
        } else {
            extra += 1;
        }
    }
    Some((kept.join("\n"), core, extra))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(lines: &[&str], i: usize) -> bool {
        flags(lines)[i]
    }

    // 값은 모두 합성이다(어느 서비스의 실제 형식도 아니다).
    const MIXED: &str = "Q9xV2mK7pL4tR8wZ3nB6yH1c";
    const LETTERS: &str = "qwertzuiopasdfghjklyxcvbnm";

    #[test]
    fn core_rule_and_same_line_keys() {
        assert!(at(&["password: Xy7pQ2rT9vW4zK8mN3bL"], 0));
        assert!(at(&[&format!("Authorization: Bearer%20{MIXED}")], 0));
        assert!(at(&[&format!("client key {MIXED}")], 0));
        assert!(at(&[&format!("키 = {MIXED}")], 0));
        assert!(!at(&["bearer 는 운반자라는 뜻이다"], 0));
        assert!(!at(&["키보드 단축키를 정리한다"], 0));
    }

    #[test]
    fn bare_values() {
        assert!(at(&[MIXED], 0));
        assert!(at(&[&format!("  \"{MIXED}\"  ")], 0));
        assert!(at(&[&format!("`{MIXED}`")], 0));
        assert!(at(&[&format!("'{MIXED}'")], 0));
        assert!(!at(&[LETTERS], 0), "숫자가 없으면 맨 값이 아니다");
        assert!(!at(&["Q9xV2mK7pL4"], 0), "20자 미만");
        assert!(!at(&[&format!("{MIXED} 를 보라")], 0), "줄 전체가 아니다");
        // 헤딩·인용·목록 항목인 값
        assert!(at(&[&format!("## {MIXED}")], 0));
        assert!(at(&[&format!("> - `{MIXED}`")], 0));
        assert!(!at(&["## 제목 Q9xV2mK7pL4tR8wZ3nB6yH1c 설명"], 0));
        // 커밋 해시만 있는 줄도 맨 값이다(넉넉하게 잡는다).
        assert!(at(&["1a695b5c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a"], 0));
    }

    #[test]
    fn context_labels_reach_two_skipped_lines() {
        assert!(at(&["API token:", LETTERS], 1));
        assert!(at(&["접속 정보:", "", LETTERS], 2));
        assert!(at(&["비밀번호", "```", LETTERS, "```"], 2));
        assert!(at(&["설정 키", "", "```sh", LETTERS], 3));
        // 라벨이 3줄 넘게 떨어지면 못 잡는다(한계).
        assert!(!at(&["API token:", "", "", "", LETTERS], 4));
        // 가장 가까운 줄만 본다.
        assert!(!at(&["API token:", "평범한 줄", LETTERS], 2));
        // 라벨 아래라도 20자 연속 토큰이 없으면 아니다.
        assert!(!at(&["메모:", "짧은 값 abc123"], 1));
        assert!(!at(&["", LETTERS], 1));
        assert!(!at(&[LETTERS], 0));
    }

    #[test]
    fn high_entropy_tokens() {
        let token = "aZ3+bY4/cX5=dW6_eV7-fU8.gT9%hS0iR1jQ2kP";
        assert!(at(&[token], 0));
        assert!(at(&[&format!("값 {token}")], 0));
        // 40자 hex(커밋 해시)는 부류가 둘이라 고엔트로피 규칙에는 걸리지 않는다.
        let hash = "1a695b5c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a";
        assert!(!high_entropy(hash, hash));
        // 긴 토큰이 줄의 70% 에 못 미치면 아니다.
        assert!(!at(
            &[&format!(
                "이 줄은 설명이 길고 긴 문자열은 일부일 뿐이라 걸리지 않는다 {token}"
            )],
            0
        ));
    }

    #[test]
    fn ordinary_text_is_not_secret() {
        for line in [
            "# 제목",
            "토큰 수를 세는 방법은 BM25 문서에 있다",
            "커밋 1a695b5c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a 를 보라",
            "https://example.com/path 에 있다",
            "",
        ] {
            assert!(!at(&[line], 0), "{line}");
        }
    }

    #[test]
    fn index_text_drops_flagged_lines_and_counts_the_extra() {
        let config = hapax_core::corpus::CorpusConfig {
            name: "t".into(),
            root: "/r".into(),
            exclude_dirs: Vec::new(),
            exclude_if_contains: vec!["acme".into()],
        };
        let filter = Filter::new(&config);
        let body =
            format!("\u{feff}앞 줄\npassword: Xy7pQ2rT9vW4zK8mN3bL\nAPI token:\n{LETTERS}\n뒷 줄");
        let (text, core, extra) = index_text(&filter, Path::new("/r/a/메모.md"), &body).unwrap();
        assert_eq!(text, "메모\n앞 줄\nAPI token:\n뒷 줄");
        assert_eq!((core, extra), (1, 1));
        // core 와 같은 제외 규칙
        assert!(index_text(&filter, Path::new("/r/a.md"), "ACME 언급").is_none());
        assert!(index_text(&filter, Path::new("/r/acme-x.md"), "본문").is_none());
        // 이 판정에 더 걸리는 줄이 없으면 core `note_text` 와 같다.
        for body in [
            "\u{feff}첫 줄\r\n둘째 줄\r\n",
            "앞\npassword: Xy7pQ2rT9vW4zK8mN3bL\n뒤",
            "",
            "\n\n",
        ] {
            let (text, core, extra) = index_text(&filter, Path::new("/r/a/n.md"), body).unwrap();
            assert_eq!(
                Some((text, core)),
                filter.note_text(Path::new("/r/a/n.md"), body)
            );
            assert_eq!(extra, 0);
        }
        // 파일 이름 줄도 문맥이 된다: 이름이 라벨이면 첫 본문 줄의 값이 빠진다.
        let (text, _, extra) = index_text(&filter, Path::new("/r/api token.md"), LETTERS).unwrap();
        assert_eq!((text.as_str(), extra), ("api token", 1));
        // 파일 이름 줄 자체는 이 판정으로 빼지 않는다(맨 값·고엔트로피 꼴의 이름). core 판정은 건다.
        for name in [
            "2026-12-09-w2-cli-design-review",
            "Release-Notes-v2.10.3-Final-Draft-2026",
        ] {
            assert!(at(&[name], 0), "{name}");
            let file = format!("/r/{name}.md");
            let (text, core, extra) = index_text(&filter, Path::new(&file), "본문").unwrap();
            assert_eq!((text, core, extra), (format!("{name}\n본문"), 0, 0));
        }
        let (text, core, _) = index_text(
            &filter,
            Path::new("/r/password Xy7pQ2rT9vW4zK8mN3bL.md"),
            "본문",
        )
        .unwrap();
        assert_eq!((text.as_str(), core), ("본문", 1));
    }
}
