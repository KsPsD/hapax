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
//! 못하게 될 뿐이다. 문맥(라벨)으로는 그대로 쓴다.
//!
//! # 토큰·조각·값
//!
//! - **토큰**: ASCII 영숫자와 `_-+/=.%` 가 이어진 것(`%` 는 URL 인코딩 값). ASCII 가 아닌 글자는 토큰을 끊는다.
//! - **조각**: 토큰을 `/`·`=` 로 다시 자른 것. `?`·`&`·`#`·`:` 는 토큰 글자가 아니라 이미 토큰을 끊는다.
//! - **경로 꼴 토큰**: `/`·`./`·`../` 로 시작하거나 `://` 를 담은 토큰. `~`·`:` 가 토큰 글자가 아니므로
//!   `~/a` 와 `https://a` 의 토큰은 각각 `/a`·`//a` 이고 `/` 로 시작한다.
//! - **값**: 경로 꼴 토큰은 조각마다, 아닌 토큰은 토큰 전체다. base64 값은 `/`·`=` 를 담으므로 조각으로 자르면
//!   짧아져 놓친다. 경로·URL 은 조각으로 봐야 무작위 조각(웹훅 경로 끝 등)만 골라낼 수 있다.
//! - **전환 비율**: 영숫자만 남겨 문자 부류(대문자·소문자·숫자)가 바뀌는 횟수를 `(영숫자 길이 − 1)` 로 나눈 것.
//!   무작위 base64·키 값은 0.55–0.65, CamelCase 식별자·kebab 제목·날짜 붙은 파일 이름은 0.35 이하다.
//! - **파일 이름 꼴**: `.` 뒤 영문자 1–5자로 끝난다.
//!
//! # 규칙(판 3)
//!
//! 줄 `i` 는 다음 가운데 하나면 비밀이다([`Rule`]).
//!
//! 1. core [`looks_secret`].
//! 2. 무작위 조각: 영숫자 24자 이상, 대문자·소문자·숫자가 다 있고, 전환 비율 0.45 이상인 조각이 있다. 경로 꼴이
//!    아닌 토큰은 토큰 전체도 같은 기준으로 본다. 줄에서 차지하는 몫은 따지지 않는다.
//! 3. 같은 줄 라벨: 열쇠 낱말([`has_key`])이 있고, 숫자와 영문자가 섞인 20자 이상 값이 있다. 파일 이름 꼴 값은 뺀다.
//! 4. 맨 값 줄: 줄 머리의 마크다운 기호(`#`·`>`·`- `·`* `·`+ `)와 앞뒤 따옴표·백틱을 뗀 줄 전체가 경로 꼴이 아닌
//!    토큰 하나이고, 20자 이상이며, 숫자와 영문자가 섞였고, 파일 이름 꼴이 아니다. 소문자 16진만으로 된 토큰
//!    (커밋 해시 등)은 뺀다.
//! 5. 윗줄 라벨: 위로 빈 줄·코드 펜스 줄을 2줄까지 건너뛴 가장 가까운 줄에 열쇠 낱말이 있고, 이 줄의 가장 긴 값이
//!    20자 이상이며 줄의 공백 아닌 글자의 50% 이상이다. `:` 로 끝나는 것만으로는 라벨이 아니다.
//!
//! # 한계
//!
//! 줄 단위 판정이다. 다음은 못 잡는다.
//!
//! - 라벨 없는 소문자 16진 키(대소문자가 섞이지 않아 무작위 조각이 아니고, 맨 값 규칙도 16진은 뺀다).
//! - 24자보다 짧은 무작위 값(라벨이 없을 때).
//! - 여러 줄에 걸친 값(PEM 본문, 줄 바꿈된 JWT), 라벨에서 3줄 넘게 떨어진 값.
//! - 파일 이름(hit 의 `path`)에 든 토큰.

use std::path::Path;

use hapax_core::corpus::{Filter, looks_secret};

/// 이 판정의 판. 규칙을 바꾸면(결과가 달라지면) 올린다. manifest 에 적고, 다르면 색인이 낡았다고 본다.
/// 테스트 `pinned_flags` 가 합성 줄 목록의 판정 결과를 고정해 둔다. 그 테스트가 깨지면 이 값도 올린다.
pub const SECRET_RULES_REVISION: u32 = 3;

/// 영문 열쇠 낱말(소문자). 낱말 경계로 맞춘다: 앞뒤가 ASCII 영숫자가 아니어야 한다. `_`·`-` 는 띄어쓰기로 본다
/// (`API_KEY`, `client-secret`, `CLIENT_ID`).
pub const EN_KEYS: [&str; 17] = [
    "password",
    "passwd",
    "passphrase",
    "secret",
    "token",
    "api key",
    "apikey",
    "access key",
    "credential",
    "credentials",
    "bearer",
    "authorization",
    "private key",
    "client key",
    "client secret",
    "client id",
    "key",
];

/// 한국어 열쇠 낱말(영문 부분은 소문자). 부분 문자열로 맞춘다. `키` 하나는 [`has_key`] 가 따로 본다.
pub const KO_KEYS: [&str; 16] = [
    "비밀번호",
    "비밀 키",
    "비밀키",
    "토큰",
    "시크릿",
    "인증키",
    "인증 키",
    "액세스 키",
    "엑세스 키",
    "클라이언트 키",
    "클라이언트 id",
    "개인 키",
    "api 키",
    "api키",
    "앱 키",
    "앱키",
];

/// 윗줄 라벨 규칙이 위로 보는 줄 수(빈 줄·펜스 줄을 2줄까지 건너뛴다).
const CONTEXT_LINES: usize = 3;
/// 같은 줄·맨 값·윗줄 라벨 규칙의 값 최소 길이.
const VALUE_MIN: usize = 20;
/// 무작위 조각의 영숫자 최소 길이.
const RANDOM_MIN: usize = 24;
/// 무작위 조각의 전환 비율 하한(%).
const RANDOM_RATIO_PERCENT: usize = 45;
/// 윗줄 라벨 규칙에서 값이 줄의 공백 아닌 글자에서 차지해야 하는 몫(%).
const LABEL_SHARE_PERCENT: usize = 50;

/// 줄이 비밀로 걸린 규칙(모듈 설명의 번호 순으로 본다).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rule {
    Core,
    Random,
    SameLine,
    Bare,
    Label,
}

/// 줄마다 비밀인가(문맥 포함).
pub fn flags(lines: &[&str]) -> Vec<bool> {
    (0..lines.len())
        .map(|i| rule_at(lines, i).is_some())
        .collect()
}

/// 줄 `i` 가 걸린 첫 규칙.
pub fn rule_at(lines: &[&str], i: usize) -> Option<Rule> {
    let line = lines[i];
    if looks_secret(line) {
        return Some(Rule::Core);
    }
    // 나머지 규칙은 모두 20자 이상 토큰이 있어야 한다. 대부분의 줄은 여기서 끝난다.
    if !has_long_token(line) {
        return None;
    }
    if random_pieces(line) > 0 {
        return Some(Rule::Random);
    }
    if values(line).any(labeled_value) && has_key(line) {
        return Some(Rule::SameLine);
    }
    if bare_value(line) {
        return Some(Rule::Bare);
    }
    if label_value(line)
        && lines[i.saturating_sub(CONTEXT_LINES)..i]
            .iter()
            .rev()
            .find(|above| !skippable(above))
            .is_some_and(|above| has_key(above))
    {
        return Some(Rule::Label);
    }
    None
}

/// 토큰 글자표: ASCII 영숫자와 `_-+/=.%`. 0x80 이상(ASCII 가 아닌 글자의 바이트)은 모두 아니다.
const TOKEN: [bool; 256] = {
    let mut table = [false; 256];
    let mut b = 0;
    while b < 128 {
        let c = b as u8;
        table[b] = c.is_ascii_alphanumeric()
            || matches!(c, b'_' | b'-' | b'+' | b'/' | b'=' | b'.' | b'%');
        b += 1;
    }
    table
};

fn token_byte(b: u8) -> bool {
    TOKEN[usize::from(b)]
}

/// 20자 이상 토큰이 있는가. 바이트로 본다: ASCII 가 아닌 글자의 바이트는 모두 0x80 이상이라 토큰을 끊는다.
/// `tokens(line).any(|t| t.len() >= 20)` 과 같다.
fn has_long_token(line: &str) -> bool {
    let mut run = 0;
    line.bytes().any(|b| {
        run = if token_byte(b) { run + 1 } else { 0 };
        run >= VALUE_MIN
    })
}

/// 줄의 토큰들. ASCII 가 아닌 글자는 토큰을 끊는다. 바이트로 훑는다: 토큰 글자는 모두 ASCII 라 토큰 경계가 늘
/// 글자 경계다.
fn tokens(line: &str) -> impl Iterator<Item = &str> {
    let b = line.as_bytes();
    let mut i = 0;
    std::iter::from_fn(move || {
        while i < b.len() && !token_byte(b[i]) {
            i += 1;
        }
        if i == b.len() {
            return None;
        }
        let start = i;
        while i < b.len() && token_byte(b[i]) {
            i += 1;
        }
        Some(&line[start..i])
    })
}

fn path_like(token: &str) -> bool {
    token.starts_with('/')
        || token.starts_with("./")
        || token.starts_with("../")
        || token.contains("://")
}

fn pieces(token: &str) -> impl Iterator<Item = &str> {
    token.split(['/', '=']).filter(|p| !p.is_empty())
}

/// 규칙 3·4·5 의 값: 경로 꼴 토큰은 조각, 아닌 토큰은 토큰 전체.
fn values(line: &str) -> impl Iterator<Item = &str> {
    tokens(line).flat_map(|t| {
        let path = path_like(t);
        t.split(move |c| path && (c == '/' || c == '='))
            .filter(|v| !v.is_empty())
    })
}

/// 무작위 조각인가: 영숫자 24자 이상, 대·소문자·숫자가 다 있고, 전환 비율 0.45 이상.
fn random(s: &str) -> bool {
    let (mut n, mut changes, mut seen) = (0usize, 0usize, [false; 3]);
    let mut previous = None;
    for b in s.bytes() {
        let class = if b.is_ascii_uppercase() {
            0
        } else if b.is_ascii_lowercase() {
            1
        } else if b.is_ascii_digit() {
            2
        } else {
            continue;
        };
        seen[class] = true;
        if previous.is_some_and(|p| p != class) {
            changes += 1;
        }
        previous = Some(class);
        n += 1;
    }
    n >= RANDOM_MIN && seen == [true; 3] && changes * 100 >= RANDOM_RATIO_PERCENT * (n - 1)
}

/// 줄에서 무작위 조각 규칙(규칙 2)을 만족하는 것의 개수. 토큰마다 무작위 조각 수를 세고, 무작위 조각이 없는데
/// 경로 꼴이 아닌 토큰 전체가 무작위면 1로 센다. 0 이 아니면 그 줄은 비밀이다. 출력 검사에도 쓴다.
pub fn random_pieces(line: &str) -> usize {
    tokens(line)
        .filter(|t| t.len() >= RANDOM_MIN)
        .map(|t| {
            let n = pieces(t).filter(|p| random(p)).count();
            if n == 0 && !path_like(t) && random(t) {
                1
            } else {
                n
            }
        })
        .sum()
}

fn mixed(value: &str) -> bool {
    let b = value.as_bytes();
    b.iter().any(u8::is_ascii_digit) && b.iter().any(u8::is_ascii_alphabetic)
}

/// `.` 뒤 영문자 1–5자로 끝난다(`notes.md`, `analysis.rs`, `example.com`).
fn file_name_like(value: &str) -> bool {
    value.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && (1..=5).contains(&ext.len())
            && ext.bytes().all(|b| b.is_ascii_alphabetic())
    })
}

/// 같은 줄 라벨 규칙이 보는 값: 20자 이상, 숫자·영문자 혼합, 파일 이름 꼴이 아니다.
fn labeled_value(value: &str) -> bool {
    value.len() >= VALUE_MIN && mixed(value) && !file_name_like(value)
}

/// 열쇠 낱말이 있는가. 영문([`EN_KEYS`])은 낱말 경계, 한국어([`KO_KEYS`])는 부분 문자열, `키` 하나는 띄어쓰기로
/// 자른 낱말 전체가 `키` 나 `키:` 일 때만 맞춘다(`키워드`·`스키마` 는 아니다). 둘 다 대소문자를 무시하고 `_`·`-` 를
/// 띄어쓰기로 본다.
///
/// 재색인 때 줄 수만 번 불린다. 그래서 소문자 사본을 만들지 않고 바이트로 맞춘다. 결과는 "소문자로 바꾸고 `_`·`-` 를
/// 띄어쓰기로 바꾼 사본에서 찾기"와 같다(테스트로 견준다).
pub fn has_key(line: &str) -> bool {
    en_key(line.as_bytes())
        || ko_key(line)
        || line.split_whitespace().any(|w| w == "키" || w == "키:")
}

/// 정규화한 바이트: ASCII 소문자, `_`·`-` 는 띄어쓰기. ASCII 영숫자인지는 바꾸지 않는다.
fn fold(b: u8) -> u8 {
    match b {
        b'_' | b'-' => b' ',
        b => b.to_ascii_lowercase(),
    }
}

/// 영문 열쇠: 낱말이 시작하는 자리(앞이 ASCII 영숫자가 아니고 지금이 ASCII 영문자)마다 열쇠를 대 보고, 끝 뒤도
/// ASCII 영숫자가 아니어야 한다. 열쇠는 모두 영문자로 시작한다.
fn en_key(b: &[u8]) -> bool {
    (0..b.len()).any(|i| {
        b[i].is_ascii_alphabetic()
            && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
            && EN_KEYS.iter().any(|k| {
                let end = i + k.len();
                end <= b.len()
                    && b[i..end].iter().zip(k.bytes()).all(|(&x, k)| fold(x) == k)
                    && !b.get(end).is_some_and(u8::is_ascii_alphanumeric)
            })
    })
}

/// 한국어 열쇠. 모두 `키`·`비밀번호`·`토큰`·`시크릿`·`클라이언트` 가운데 하나를 담으므로, 그것이 없으면 사본을
/// 만들지 않고 끝낸다.
fn ko_key(line: &str) -> bool {
    if !["키", "비밀번호", "토큰", "시크릿", "클라이언트"]
        .iter()
        .any(|k| line.contains(k))
    {
        return false;
    }
    let folded: String = line
        .chars()
        .map(|c| match c {
            '_' | '-' => ' ',
            c => c.to_ascii_lowercase(),
        })
        .collect();
    KO_KEYS.iter().any(|k| folded.contains(k))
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

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn bare_value(line: &str) -> bool {
    let value = strip_block_markers(line)
        .trim_matches(['"', '\'', '`'])
        .trim();
    value.len() >= VALUE_MIN
        && value.bytes().all(token_byte)
        && !path_like(value)
        && mixed(value)
        && !file_name_like(value)
        && !lower_hex(value)
}

/// 윗줄 라벨 규칙의 값 조건: 가장 긴 값이 20자 이상이고 줄의 공백 아닌 글자의 50% 이상이다.
fn label_value(line: &str) -> bool {
    let longest = values(line).map(str::len).max().unwrap_or(0);
    longest >= VALUE_MIN && {
        let visible = line.chars().filter(|c| !c.is_whitespace()).count();
        longest * 100 >= visible * LABEL_SHARE_PERCENT
    }
}

/// 윗줄 라벨 규칙에서 건너뛰는 줄: 빈 줄과 코드 펜스 줄.
fn skippable(line: &str) -> bool {
    let t = line.trim();
    t.is_empty() || t.starts_with("```") || t.starts_with("~~~")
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

/// 테스트 값: 고정 시드 splitmix64 로 만든 영숫자 `len` 자 가운데, 시드를 하나씩 올려 가며 처음으로 무작위 조각
/// 규칙을 만족하는 것. 실제 비밀처럼 보이는 상수를 소스에 두지 않으려는 것이다.
#[cfg(test)]
pub(crate) fn test_value(seed: u64, len: usize) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    (seed..)
        .map(|s| {
            let mut state = s;
            (0..len)
                .map(|_| {
                    state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                    let mut z = state;
                    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                    z ^= z >> 31;
                    char::from(ALPHABET[(z % 62) as usize])
                })
                .collect::<String>()
        })
        .find(|v| random(v))
        .expect("시드를 올리면 언젠가 맞는다")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(lines: &[&str], i: usize) -> bool {
        flags(lines)[i]
    }

    fn rule(lines: &[&str], i: usize) -> Option<Rule> {
        rule_at(lines, i)
    }

    /// 숫자 없는 소문자 값(윗줄 라벨로만 걸린다).
    const LETTERS: &str = "qwertzuiopasdfghjklyxcvbnm";
    const HASH: &str = "1a695b5c3d2e1f0a9b8c7d6e5f4a3b2c1d0e9f8a";

    #[test]
    fn tokens_pieces_and_values() {
        let line = "a https://h.example.com/s/T0AA/B0BB/xyz?k=v&x=1#f ~/n/m.md ./r/s ../t/u w/x=y";
        let toks: Vec<&str> = tokens(line).collect();
        assert_eq!(
            toks,
            [
                "a",
                "https",
                "//h.example.com/s/T0AA/B0BB/xyz",
                "k=v",
                "x=1",
                "f",
                "/n/m.md",
                "./r/s",
                "../t/u",
                "w/x=y"
            ]
        );
        let paths: Vec<bool> = toks.iter().map(|t| path_like(t)).collect();
        assert_eq!(
            paths,
            [
                false, false, true, false, false, false, true, true, true, false
            ]
        );
        let vals: Vec<&str> = values(line).collect();
        assert_eq!(
            vals,
            [
                "a",
                "https",
                "h.example.com",
                "s",
                "T0AA",
                "B0BB",
                "xyz",
                "k=v",
                "x=1",
                "f",
                "n",
                "m.md",
                ".",
                "r",
                "s",
                "..",
                "t",
                "u",
                "w/x=y"
            ]
        );
        assert!(file_name_like("analysis.rs") && file_name_like("2026-12-09-notes.md"));
        assert!(
            !file_name_like(".md") && !file_name_like("v2.10.3") && !file_name_like("a.json5x")
        );
    }

    #[test]
    fn transition_ratio_separates_random_from_names() {
        for (seed, len) in [(1, 24), (2, 34), (3, 40), (4, 50)] {
            let v = test_value(seed, len);
            assert_eq!(v.len(), len);
            assert!(random(&v));
        }
        for name in [
            "TestHapaxCliIndexTextDropsFlaggedLines",
            "2026-12-09-W2-cli-review-notes",
            "Release-Notes-v2.10.3-Final-Draft-2026",
            "ParseHTTPResponse2xxStatusCodes",
            HASH,
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789",
        ] {
            assert!(!random(name), "{name}");
        }
        // 23자 무작위는 길이가 모자란다.
        assert!(!random(&test_value(5, 24)[..23]));
    }

    #[test]
    fn random_pieces_rule() {
        let v24 = test_value(1, 24);
        let v40 = test_value(3, 40);
        // 줄에서 차지하는 몫을 따지지 않는다: 문장 안 값 하나.
        let line = format!("어제 받은 값 {v40} 을 넣어 두었고 설명은 이렇게 길게 이어진다");
        assert_eq!(rule(&[&line], 0), Some(Rule::Random));
        // 경로·URL 은 조각마다 본다: 웹훅 경로 끝의 무작위 조각.
        let hook =
            format!("Slack 웹훅 https://hooks.example.com/services/T0AAAAAAA/B0BBBBBBB/{v24}");
        assert_eq!(random_pieces(&hook), 1);
        assert_eq!(rule(&[&hook], 0), Some(Rule::Random));
        // `/`·`+`·`=` 가 섞인 base64 는 조각이 짧아도 토큰 전체로 본다.
        let b64 = format!("{}/{}/{}==", &v40[..12], &v40[12..26], &v40[26..]);
        assert!(pieces(&b64).all(|p| !random(p)));
        assert_eq!(random_pieces(&format!("값 {b64}")), 1);
        // 경로 꼴 토큰은 전체를 보지 않는다.
        assert_eq!(random_pieces(&format!("/{b64}")), 0);
        // 한 줄에 둘.
        let two = format!(
            "클라이언트 시크릿 ID {} 클라이언트 시크릿 {}",
            test_value(2, 34),
            test_value(4, 50)
        );
        assert_eq!(random_pieces(&two), 2);
        assert_eq!(rule(&[&two], 0), Some(Rule::Random));
    }

    #[test]
    fn keys_match_words() {
        for line in [
            "password",
            "API_KEY=x",
            "export api-key",
            "client-secret",
            "CLIENT_ID",
            "Authorization: Bearer x",
            "the private key",
            "access_key",
            "AWS_SECRET_ACCESS_KEY",
            "my credentials",
            "token값",
            "비밀번호",
            "비밀 키",
            "클라이언트 시크릿",
            "클라이언트 ID 는",
            "API키",
            "앱 키",
            "인증키 발급",
            "액세스 키",
            "엑세스 키",
            "개인 키",
            "키: 값",
            "설정 키",
            "접속 토큰:",
        ] {
            assert!(has_key(line), "{line}");
        }
        for line in [
            "tokenizer",
            "secretary",
            "keyboard",
            "monkey",
            "keys",
            "passwords",
            "키워드",
            "스키마",
            "단축키를 정리한다",
            "키보드",
            "접속 정보:",
        ] {
            assert!(!has_key(line), "{line}");
        }
    }

    /// 판 3 의 첫 구현(소문자 사본에서 찾기). 빠른 [`has_key`] 와 견준다. 토큰은 글자로 자른 것과 견준다.
    fn has_key_reference(line: &str) -> bool {
        let lower: String = line
            .chars()
            .map(|c| match c {
                '_' | '-' => ' ',
                c => c.to_ascii_lowercase(),
            })
            .collect();
        let bytes = lower.as_bytes();
        let word_in = |needle: &str| {
            lower.match_indices(needle).any(|(at, _)| {
                let before = at.checked_sub(1).map(|j| bytes[j]);
                let after = bytes.get(at + needle.len()).copied();
                !before.is_some_and(|b| b.is_ascii_alphanumeric())
                    && !after.is_some_and(|b| b.is_ascii_alphanumeric())
            })
        };
        EN_KEYS.iter().any(|k| word_in(k))
            || KO_KEYS.iter().any(|k| lower.contains(k))
            || line.split_whitespace().any(|w| w == "키" || w == "키:")
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4096))]
        #[test]
        fn fast_key_and_token_checks_match_the_reference(
            parts in proptest::collection::vec(
                proptest::sample::select(vec![
                    "key", "KEY", "Key", "keys", "monkey", "token", "Tokenizer", "secret", "SECRET",
                    "client", "id", "ID", "api", "access", "private", "pass", "password", "bearer",
                    "authorization", "credential", "credentials", "passphrase", "apikey", "passwd",
                    "_", "-", " ", "  ", "\t", ":", "=", "/", ".", "a", "Z", "9", "0x1F",
                    "키", "키:", "비밀", "번호", "비밀번호", "토큰", "시크릿", "인증", "액세스", "엑세스",
                    "클라이언트", "개인", "앱", "API", "스키마", "가", "é", "😀",
                ]),
                0..14,
            )
        ) {
            let line: String = parts.concat();
            proptest::prop_assert_eq!(has_key(&line), has_key_reference(&line), "{:?}", line);
            let reference: Vec<&str> = line
                .split(|c: char| !(c.is_ascii() && token_byte(c as u8)))
                .filter(|t| !t.is_empty())
                .collect();
            proptest::prop_assert_eq!(tokens(&line).collect::<Vec<_>>(), reference.clone());
            proptest::prop_assert_eq!(
                has_long_token(&line),
                reference.iter().any(|t| t.len() >= VALUE_MIN),
                "{:?}",
                line
            );
        }
    }

    #[test]
    fn same_line_labels() {
        let mixed = "abc123def456ghi789jkl0mn";
        // core 열쇠(`api_key` 등)가 든 줄은 core 가 먼저 잡는다. CLI 만의 열쇠로 시험한다.
        assert_eq!(rule(&[&format!("API_KEY {mixed}")], 0), Some(Rule::Core));
        assert_eq!(
            rule(&[&format!("CLIENT-ID {mixed}")], 0),
            Some(Rule::SameLine)
        );
        assert_eq!(rule(&[&format!("키 = {mixed}")], 0), Some(Rule::SameLine));
        assert_eq!(
            rule(
                &[&format!("curl -H Authorization%3A%20Bearer%20{mixed}")],
                0
            ),
            Some(Rule::SameLine)
        );
        // 파일 이름 꼴 값, 낱말 안의 열쇠, 숫자 없는 값은 아니다. (core 는 `token`·`secret` 을 부분 문자열로
        // 보므로 core 열쇠가 아닌 `key` 로 시험한다.)
        assert!(!at(&["key 파일은 hapax-core-2026-config.toml 에 있다"], 0));
        assert!(!at(&[&format!("keyboard {mixed}")], 0));
        assert!(!at(&["secret 은 qwertzuiopasdfghjklyxcvbnm 이다"], 0));
        // 경로 꼴 토큰은 조각이 값이다: 조각이 20자 미만이면 아니다.
        assert!(!at(
            &["key 경로 /home/u/proj/crates/hapax-core/src/analysis2.rs"],
            0
        ));
    }

    #[test]
    fn bare_values() {
        let mixed = "abc123def456ghi789jkl0mn";
        assert_eq!(rule(&[mixed], 0), Some(Rule::Bare));
        for line in [
            format!("  \"{mixed}\"  "),
            format!("`{mixed}`"),
            format!("'{mixed}'"),
            format!("## {mixed}"),
            format!("> - `{mixed}`"),
        ] {
            assert_eq!(rule(&[&line], 0), Some(Rule::Bare), "{line}");
        }
        assert!(!at(&[LETTERS], 0), "숫자가 없으면 맨 값이 아니다");
        assert!(!at(&["abc123def456ghi"], 0), "20자 미만");
        assert!(!at(&[&format!("{mixed} 를 보라")], 0), "줄 전체가 아니다");
        // 경로·URL·파일 이름·소문자 16진은 맨 값이 아니다.
        for line in [
            "/home/u/proj/crates/hapax-core/src/analysis.rs",
            "https://github.com/org/repo/pull/123",
            "2026-12-09-W2-cli-review-notes.md",
            HASH,
            &format!("- {HASH}"),
        ] {
            assert!(!at(&[line], 0), "{line}");
        }
    }

    #[test]
    fn above_line_labels() {
        assert_eq!(rule(&["API token:", LETTERS], 1), Some(Rule::Label));
        assert!(at(&["비밀번호", "```", LETTERS, "```"], 2));
        assert!(at(&["설정 키", "", "```sh", LETTERS], 3));
        assert!(at(&["접속 토큰:", "", "```", LETTERS, "```"], 3));
        // `:` 로 끝나는 것만으로는 라벨이 아니다.
        assert!(!at(&["접속 정보:", "", LETTERS], 2));
        // 라벨이 3줄 넘게 떨어지면 못 잡는다(한계). 가장 가까운 줄만 본다.
        assert!(!at(&["API token:", "", "", "", LETTERS], 4));
        assert!(!at(&["API token:", "평범한 줄", LETTERS], 2));
        // 값이 줄의 절반에 못 미치면 아니다.
        assert!(!at(
            &[
                "API token:",
                &format!(
                    "값은 {LETTERS} 이고 뒤에 설명이 정말로 길게 붙어 있어서 이 줄의 절반을 넘지 못한다"
                )
            ],
            1
        ));
        // 낱말 안의 열쇠는 라벨이 아니다. 경로 꼴 토큰은 조각이 값이라 짧다.
        assert!(!at(
            &["tokenizer 를 바꾼 파일", "crates/hapax-core/src/lexicon.rs"],
            1
        ));
        assert!(at(
            &["token 을 바꾼 파일", "crates/hapax-core/src/lexicon.rs"],
            1
        ));
        assert!(!at(
            &[
                "API token:",
                "/home/u/proj/crates/hapax-core/src/analysis.rs"
            ],
            1
        ));
        assert!(!at(&["메모:", "짧은 값 abc123"], 1));
        assert!(!at(&["", LETTERS], 1));
    }

    /// 규칙마다 걸리는 줄과 안 걸리는 줄. 무작위 값은 고정 시드로 만든다. (줄, 걸리나, 무엇을 보나)
    fn pinned_lines() -> Vec<(String, bool, &'static str)> {
        let v = test_value;
        let plain = "abcdefghijklmnop0123456789"; // 혼합이지만 무작위는 아니다(대문자 없음)
        let mut lines: Vec<(String, bool, &'static str)> = vec![
            // 1 core
            (format!("password: {plain}"), true, "core: 열쇠 + 혼합 연속"),
            (format!("AWS_SECRET_ACCESS_KEY={}", v(1, 40)), true, "core"),
            ("token 이라는 낱말만 있는 줄".into(), false, "core: 값 없음"),
            // 2 무작위 조각
            (
                format!("문장 가운데 {} 값", v(2, 40)),
                true,
                "무작위: 문장 안",
            ),
            (
                format!(
                    "https://hooks.example.com/services/T0AAAAAAA/B0BBBBBBB/{}",
                    v(3, 24)
                ),
                true,
                "무작위: 경로 조각",
            ),
            (
                format!("Authorization: Bearer {}", v(4, 32)),
                true,
                "무작위: Bearer",
            ),
            (format!("| zebra | {} |", v(5, 24)), true, "무작위: 표 칸"),
            (
                format!("[x](https://h.example/cb?code={}&zebra=1)", v(6, 24)),
                true,
                "무작위: URL 쿼리 값",
            ),
            (
                format!("짧은 값 {} 은 남는다", &v(7, 24)[..23]),
                false,
                "무작위: 24자 미만",
            ),
            (
                "/home/u/proj/crates/hapax-core/src/analysis.rs".into(),
                false,
                "경로",
            ),
            ("https://github.com/org/repo/pull/123".into(), false, "URL"),
            (
                "변수 CamelCaseIdentifierWithNumbers2026Value 를 고쳤다".into(),
                false,
                "무작위: CamelCase 는 전환 비율이 낮다",
            ),
            // 3 같은 줄 라벨
            (format!("api key {plain}"), true, "같은 줄: 영문"),
            (
                format!("CLIENT-ID {plain}"),
                true,
                "같은 줄: `-` 는 띄어쓰기",
            ),
            (format!("앱 키 {plain}"), true, "같은 줄: 한국어"),
            (format!("키: {plain}"), true, "같은 줄: `키:` 낱말"),
            (
                "보통 줄(위의 `키:` 가 아래 줄의 라벨이 되지 않게)".into(),
                false,
                "보통",
            ),
            (format!("keyboard {plain}"), false, "같은 줄: 낱말 경계"),
            (
                format!("키워드 {plain}"),
                false,
                "같은 줄: `키` 는 낱말 전체만",
            ),
            (
                "key: report-2026-12-09-notes.md".into(),
                false,
                "같은 줄: 파일 이름 꼴",
            ),
            // 4 맨 값
            (plain.into(), true, "맨 값"),
            (
                "- `snake_case_value_2026_abcdef`".into(),
                true,
                "맨 값: 목록·백틱",
            ),
            (
                "2026-12-09-W2-cli-review-notes.md".into(),
                false,
                "맨 값: 파일 이름 꼴",
            ),
            ("ab12".repeat(10), false, "맨 값: 소문자 16진(커밋 해시)"),
            (
                "../relative/path/to/some/file2026".into(),
                false,
                "맨 값: 경로 꼴",
            ),
            // 5 윗줄 라벨
            ("접속 토큰:".into(), false, "라벨 줄"),
            (format!("값은 {plain}"), true, "윗줄: 바로 위"),
            ("secret 은 아래에".into(), false, "라벨 줄"),
            (String::new(), false, "빈 줄"),
            ("```".into(), false, "펜스"),
            (format!("값 {plain}"), true, "윗줄: 빈 줄·펜스 건너뜀"),
            ("```".into(), false, "펜스"),
            ("설정:".into(), false, "`:` 만 있는 줄"),
            (format!("값은 {plain}"), false, "윗줄: 열쇠 낱말 없음"),
            ("token 설명".into(), false, "라벨 줄"),
            (
                format!(
                    "이 문장은 꽤 길어서 값 {plain} 이 줄의 절반이 안 되는 줄이다 정말로 그렇게 아주 많이 길다"
                ),
                false,
                "윗줄: 값이 50% 미만",
            ),
            ("password 안내".into(), false, "라벨 줄"),
            ("보통 줄 하나".into(), false, "보통"),
            (
                format!("값은 {plain}"),
                false,
                "윗줄: 가장 가까운 윗줄에 열쇠 없음",
            ),
            ("tokenizer 를 바꾼 파일".into(), false, "낱말 경계"),
            (
                "crates/hapax-core/src/lexicon.rs".into(),
                false,
                "윗줄: tokenizer 는 열쇠 아님",
            ),
            ("그냥 평범한 한국어 문장이다.".into(), false, "보통"),
        ];
        lines.push((
            format!("{}{}", "가".repeat(3), v(8, 24)),
            true,
            "무작위: 한글에 붙은 값",
        ));
        lines
    }

    /// 판정 결과 고정. 줄마다 기대값을 보고, 결과 비트열의 sha256 을 고정한다.
    #[test]
    fn pinned_flags() {
        use sha2::Digest;
        let cases = pinned_lines();
        let lines: Vec<&str> = cases.iter().map(|(l, _, _)| l.as_str()).collect();
        let got = flags(&lines);
        for ((line, want, what), got) in cases.iter().zip(&got) {
            assert_eq!(got, want, "{what}: {line:?}");
        }
        let bits: String = got.iter().map(|&b| if b { '1' } else { '0' }).collect();
        let lines_hash =
            hapax_core::analysis::hex(&sha2::Sha256::digest(lines.join("\n").as_bytes()));
        let bits_hash = hapax_core::analysis::hex(&sha2::Sha256::digest(bits.as_bytes()));
        // 이 값이 바뀌면 SECRET_RULES_REVISION 도 올린다. 입력 줄을 바꿨으면 둘 다 다시 고정한다.
        assert_eq!(
            (lines_hash.as_str(), bits_hash.as_str()),
            (PINNED_LINES_SHA256, PINNED_FLAGS_SHA256),
            "{bits}"
        );
    }

    const PINNED_LINES_SHA256: &str =
        "0bf558933576743046530ea3c88bc6ae68a1fe5b0170688af91c6bc9af95f36c";
    const PINNED_FLAGS_SHA256: &str =
        "be20b94cdc3153616f87d2dbfc34ad9c9825eb02686e768b41ea2b01251653b5";

    #[test]
    fn ordinary_lines_are_kept() {
        for line in [
            "# 제목",
            "토큰 수를 세는 방법은 BM25 문서에 있다",
            &format!("커밋 {HASH} 를 보라"),
            HASH,
            "https://example.com/path 에 있다",
            "/home/u/proj/crates/hapax-core/src/analysis.rs",
            "https://github.com/org/repo/pull/123",
            "2026-12-09-W2-cli-review-notes.md",
            "- [TestHapaxCliIndexTextDropsFlaggedLines](src/secret.rs)",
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
        let password = format!("password: {}", test_value(7, 24));
        let body = format!("\u{feff}앞 줄\n{password}\nAPI token:\n{LETTERS}\n뒷 줄");
        let (text, core, extra) = index_text(&filter, Path::new("/r/a/메모.md"), &body).unwrap();
        assert_eq!(text, "메모\n앞 줄\nAPI token:\n뒷 줄");
        assert_eq!((core, extra), (1, 1));
        // core 와 같은 제외 규칙
        assert!(index_text(&filter, Path::new("/r/a.md"), "ACME 언급").is_none());
        assert!(index_text(&filter, Path::new("/r/acme-x.md"), "본문").is_none());
        // 이 판정에 더 걸리는 줄이 없으면 core `note_text` 와 같다.
        for body in [
            "\u{feff}첫 줄\r\n둘째 줄\r\n",
            &format!("앞\n{password}\n뒤"),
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
        // 파일 이름 줄 자체는 이 판정으로 빼지 않는다(맨 값·무작위 꼴의 이름). core 판정은 건다.
        for name in [
            "2026-12-09-w2-cli-design-review".to_owned(),
            test_value(8, 30),
        ] {
            assert!(at(&[&name], 0), "{name}");
            let file = format!("/r/{name}.md");
            let (text, core, extra) = index_text(&filter, Path::new(&file), "본문").unwrap();
            assert_eq!((text, core, extra), (format!("{name}\n본문"), 0, 0));
        }
        let file = format!("/r/{password}.md");
        let (text, core, _) = index_text(&filter, Path::new(&file), "본문").unwrap();
        assert_eq!((text.as_str(), core), ("본문", 1));
    }
}
