//! 응답: 한 줄 JSON(`--json`, 64 KiB 상한)과 사람용 출력.
//!
//! 사람용 출력은 터미널에 그대로 나가므로 노트 글·헤딩·경로의 제어 문자와 서식 문자를 보이는 꼴로 바꾼다
//! ([`visible`]).
//! JSON 은 serde 가 제어 문자를 이스케이프하므로 글을 바꾸지 않는다(snippet 이 원본 바이트 그대로라는 계약).

use std::borrow::Cow;
use std::fmt::Write as _;

use anyhow::Result;
use serde::Serialize;
use unicode_general_category::{GeneralCategory, get_general_category};

use crate::query::HitOut;
use crate::store::{RefreshKind, StaleReport};

/// 응답 한 줄(개행 포함)의 바이트 상한.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// `--json` 응답.
#[derive(Debug, Clone, Serialize)]
pub struct Response {
    pub corpus: String,
    /// manifest sha256 앞 16자. 같은 값이면 같은 색인·파일 목록이다.
    pub snapshot: String,
    pub arm: &'static str,
    pub k1: f64,
    pub b: f64,
    pub query: String,
    /// 이번 호출에서 재색인했다(`--refresh auto`). 병합도 재색인이다. touch 만 고친 경우는 `false` 다.
    pub refreshed: bool,
    /// 이번 호출에서 색인을 최신으로 만든 방법: `full`(전체 재색인), `merge`(바뀐 문서만 분석해 병합), `touch`
    /// (manifest 의 크기·mtime 만 고침). 이미 최신이었거나 `--refresh never` 면 `null`.
    pub refresh_kind: Option<RefreshKind>,
    /// `--refresh never` 로 낡은 색인을 썼으면 낡은 정도, 아니면 null. hit 의 `stale`(그 파일이 색인 뒤 바뀌었나)과
    /// 다른 것이라 이름을 달리 둔다.
    pub index_stale: Option<StaleReport>,
    pub took_ms: f64,
    /// 64 KiB 상한 때문에 뒤쪽 hit 를 버렸다.
    pub truncated: bool,
    /// `--explain` 을 받았지만 hit 하나도 explain 과 함께 64 KiB 에 들어가지 않아, 모든 hit 의 `explain` 을 `null`
    /// 로 했다.
    pub explain_dropped: bool,
    /// 검색 엔진이 낸 hit 가운데 지금 설정의 제외 규칙에 걸려 내지 않은 수. hit 가 k 개보다 적을 때 "맞는 문서가
    /// 적다"와 "걸러졌다"를 가른다.
    pub filtered: usize,
    pub hits: Vec<HitOut>,
}

/// 제어 문자를 `cat -v` 꼴로 바꾼다. `\n`·`\t` 는 둔다. C0 은 `^@`–`^_`, DEL 은 `^?`, C1(U+0080–U+009F)은
/// `M-^@`–`M-^_` 다. 터미널 이스케이프(`ESC [ …`)가 화면을 바꾸지 못하게 한다.
///
/// 유니코드 서식 문자(일반 범주 `Cf`: 양방향 제어 U+202A–U+202E·U+2066–U+2069, 제로폭 U+200B–U+200F, BOM 등)는
/// `\u{202e}` 꼴로 바꾼다. 화면을 제어하지는 못하지만 경로·글이 뒤집혀 보이거나 보이지 않는 글자가 숨는다.
pub fn visible(text: &str) -> Cow<'_, str> {
    let control = |c: char| c.is_control() && c != '\n' && c != '\t';
    let format = |c: char| !c.is_ascii() && get_general_category(c) == GeneralCategory::Format;
    if !text.chars().any(|c| control(c) || format(c)) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c as u32 {
            _ if format(c) => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
            _ if !control(c) => out.push(c),
            0x7F => out.push_str("^?"),
            code @ 0x80..=0x9F => {
                out.push_str("M-^");
                out.push(char::from(u8::try_from(code - 0x80 + 0x40).unwrap_or(b'?')));
            }
            code => {
                out.push('^');
                out.push(char::from(u8::try_from(code + 0x40).unwrap_or(b'?')));
            }
        }
    }
    Cow::Owned(out)
}

impl Response {
    /// 개행까지 [`MAX_RESPONSE_BYTES`] 이하인 한 줄 JSON. hit 가 있었으면 첫 hit 는 늘 남긴다.
    ///
    /// 1. 넘으면 뒤쪽 hit 부터 버리고 `truncated` 를 켠다.
    /// 2. 첫 hit 하나도 들어가지 않으면, explain 이 있을 때 모든 hit 의 `explain` 을 `null` 로 하고
    ///    (`explain_dropped`) 1 을 처음부터 다시 한다. explain 은 hit 마다 질의 단어 수만큼이라 크기가 거의 같다.
    ///    그래서 첫 hit 의 explain 이 안 들어가면 다른 hit 의 explain 도 함께 넣을 수 없다.
    /// 3. 그래도 첫 hit 가 안 들어가면 오류다. hit 가 있었는데 빈 `hits` 를 내면 "결과 없음"으로 읽히기 때문이다.
    pub fn to_json_line(mut self) -> Result<String> {
        self.took_ms = (self.took_ms * 10.0).round() / 10.0;
        let hits = std::mem::take(&mut self.hits);
        if let Some(line) = self.fit(hits.clone())? {
            return Ok(line);
        }
        if hits.iter().any(|h| h.explain.is_some()) {
            self.explain_dropped = true;
            let bare = hits
                .into_iter()
                .map(|h| HitOut { explain: None, ..h })
                .collect();
            if let Some(line) = self.fit(bare)? {
                return Ok(line);
            }
        }
        anyhow::bail!("첫 hit 하나도 응답 상한 {MAX_RESPONSE_BYTES} 바이트에 들어가지 않는다")
    }

    /// `hits` 를 앞에서부터 남기고 뒤에서부터 버려 상한에 맞춘 줄. hit 가 있었는데 첫 hit 도 안 들어가면 `None`.
    fn fit(&mut self, hits: Vec<HitOut>) -> Result<Option<String>> {
        let had = hits.len();
        self.hits = hits;
        loop {
            self.truncated = self.hits.len() < had;
            let mut line = serde_json::to_string(&self)?;
            line.push('\n');
            if line.len() <= MAX_RESPONSE_BYTES {
                return Ok(Some(line));
            }
            anyhow::ensure!(had > 0, "hit 없이도 응답이 {} 바이트다", line.len());
            if self.hits.len() == 1 {
                return Ok(None);
            }
            self.hits.pop();
        }
    }

    /// 사람용: 낡았으면 맨 위에 경고 줄, hit 마다 `점수  경로:시작줄-끝줄  [H1 › H2]` 와 들여 쓴 snippet.
    pub fn to_human(&self) -> String {
        let mut out = String::new();
        if let Some(stale) = &self.index_stale {
            let _ = writeln!(
                out,
                "⚠ 색인이 낡았다(추가 {} · 변경 {} · 삭제 {}{}) — 옛 색인의 결과다. --refresh auto 나 `hapax index --corpus {} --arm {}` 로 다시 만든다",
                stale.added,
                stale.changed,
                stale.removed,
                if stale.skipped {
                    " · 건너뛴 폴더·이름 바뀜"
                } else {
                    ""
                },
                self.corpus,
                self.arm
            );
        }
        if self.hits.is_empty() {
            out.push_str("결과 없음\n");
        }
        for hit in &self.hits {
            let _ = write!(out, "{:.2}  {}", hit.score, visible(&hit.path));
            if let Some([s, e]) = hit.line_range {
                let _ = write!(out, ":{s}-{e}");
            }
            if !hit.heading_path.is_empty() {
                let _ = write!(out, "  [{}]", visible(&hit.heading_path.join(" › ")));
            }
            if hit.stale {
                out.push_str("  ⚠ 색인 뒤 바뀌었거나 없는 파일");
            }
            out.push('\n');
            for line in hit.snippet.lines() {
                let _ = writeln!(out, "    {}", visible(line));
            }
            if let Some(terms) = &hit.explain {
                for t in terms {
                    let _ = writeln!(
                        out,
                        "    = {} ×{}  df {}  idf {:.4}  tf {}  → {:.4}",
                        visible(&t.term),
                        t.count,
                        t.df,
                        t.idf,
                        t.tf,
                        t.contribution
                    );
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(i: usize, snippet: &str) -> HitOut {
        HitOut {
            id: format!("n{i:016x}"),
            path: format!("/notes/{i}.md"),
            heading_path: vec!["H1".into(), "H2".into()],
            byte_range: Some([0, snippet.len()]),
            line_range: Some([1, 1]),
            score: 1.0 / (i + 1) as f64,
            snippet: snippet.to_owned(),
            stale: false,
            explain: None,
        }
    }

    fn response(hits: Vec<HitOut>) -> Response {
        Response {
            corpus: "t".into(),
            snapshot: "0123456789abcdef".into(),
            arm: "ws",
            k1: 0.9,
            b: 0.4,
            query: "q".into(),
            refreshed: false,
            refresh_kind: None,
            index_stale: None,
            took_ms: 1.234,
            truncated: false,
            explain_dropped: false,
            filtered: 0,
            hits,
        }
    }

    fn explained(mut h: HitOut, terms: usize) -> HitOut {
        h.explain = Some(
            (0..terms)
                .map(|i| crate::query::ExplainTerm {
                    term: format!("w{i:04}"),
                    count: 1,
                    df: 3,
                    idf: 1.234_567_890_123_4,
                    tf: 0,
                    contribution: 0.0,
                })
                .collect(),
        );
        h
    }

    /// explain 이 커서 hit 하나도 들어가지 않으면 explain 을 버리고 hit 를 남긴다(빈 `hits` 를 내지 않는다).
    #[test]
    fn explain_is_dropped_before_the_first_hit() {
        // explain 단어 하나가 JSON 에서 90 바이트쯤이라 1,000개면 hit 하나가 64 KiB 를 넘는다.
        for k in [1, 20] {
            let hits = (0..k).map(|i| explained(hit(i, "짧다"), 1_000)).collect();
            let line = response(hits).to_json_line().unwrap();
            assert!(line.len() <= MAX_RESPONSE_BYTES);
            let value: serde_json::Value = serde_json::from_str(&line).unwrap();
            assert_eq!(value["explain_dropped"], true, "{k}");
            assert_eq!(value["truncated"], false, "{k}");
            let kept = value["hits"].as_array().unwrap();
            assert_eq!(kept.len(), k, "{k}");
            assert!(kept.iter().all(|h| h["explain"].is_null()));
        }
        // 들어가면 explain 을 그대로 둔다.
        let line = response(vec![explained(hit(0, "짧다"), 10)])
            .to_json_line()
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["explain_dropped"], false);
        assert_eq!(value["hits"][0]["explain"].as_array().unwrap().len(), 10);
        // explain 이 hit 몇 개만 막으면 hit 를 버리고 explain 은 남긴다.
        let hits = (0..5).map(|i| explained(hit(i, "짧다"), 300)).collect();
        let value: serde_json::Value =
            serde_json::from_str(&response(hits).to_json_line().unwrap()).unwrap();
        assert_eq!(value["explain_dropped"], false);
        assert_eq!(value["truncated"], true);
        let kept = value["hits"].as_array().unwrap();
        assert!(!kept.is_empty() && kept.len() < 5, "{}", kept.len());
        assert!(kept.iter().all(|h| h["explain"].is_array()));
    }

    /// explain 없이도 첫 hit 가 안 들어가면 빈 `hits` 대신 오류다.
    #[test]
    fn a_first_hit_that_cannot_fit_is_an_error() {
        let mut big = hit(0, "짧다");
        big.heading_path = vec!["\u{1}".repeat(20_000)];
        let err = response(vec![big]).to_json_line().unwrap_err();
        assert!(err.to_string().contains("첫 hit"), "{err}");
    }

    #[test]
    fn json_is_capped_by_dropping_trailing_hits() {
        // 글자마다 \u 이스케이프가 붙는 제어 문자로 hit 하나를 2 KiB 가까이 키운다.
        let big = "\u{1}".repeat(320);
        let line = response((0..50).map(|i| hit(i, &big)).collect())
            .to_json_line()
            .unwrap();
        assert!(line.len() <= MAX_RESPONSE_BYTES && line.ends_with('\n'));
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["truncated"], true);
        let kept = value["hits"].as_array().unwrap().len();
        assert!(kept > 0 && kept < 50, "{kept}");
        // 앞쪽 hit 가 남는다.
        assert_eq!(value["hits"][0]["id"], "n0000000000000000");
        assert_eq!(value["took_ms"], 1.2);

        let small = response(vec![hit(0, "짧다")]).to_json_line().unwrap();
        let value: serde_json::Value = serde_json::from_str(&small).unwrap();
        assert_eq!(value["truncated"], false);
        assert_eq!(value["index_stale"], serde_json::Value::Null);
        assert_eq!(value["refresh_kind"], serde_json::Value::Null);
        let mut merged = response(vec![]);
        merged.refreshed = true;
        merged.refresh_kind = Some(RefreshKind::Merge);
        let value: serde_json::Value =
            serde_json::from_str(&merged.to_json_line().unwrap()).unwrap();
        assert_eq!(value["refresh_kind"], "merge");
    }

    #[test]
    fn human_output_has_a_header_line_per_hit() {
        let mut r = response(vec![hit(0, "첫 줄\r\n둘째 줄")]);
        r.index_stale = Some(StaleReport {
            added: 1,
            changed: 2,
            removed: 3,
            skipped: true,
        });
        let text = r.to_human();
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines[0]
                .starts_with("⚠ 색인이 낡았다(추가 1 · 변경 2 · 삭제 3 · 건너뛴 폴더·이름 바뀜)")
        );
        assert_eq!(lines[1], "1.00  /notes/0.md:1-1  [H1 › H2]");
        assert_eq!(lines[2], "    첫 줄");
        assert_eq!(lines[3], "    둘째 줄");
        assert_eq!(response(Vec::new()).to_human(), "결과 없음\n");
    }

    /// 서식 문자(Cf)는 `\u{…}` 꼴이 된다. 사람용 출력의 경로·헤딩·snippet 에 그대로 나가지 않는다.
    #[test]
    fn format_characters_are_made_visible() {
        assert_eq!(visible("a\u{202e}b\u{200b}c"), "a\\u{202e}b\\u{200b}c");
        assert_eq!(
            visible("\u{2066}x\u{2069}\u{feff}\u{ad}"),
            "\\u{2066}x\\u{2069}\\u{feff}\\u{ad}"
        );
        // 서식 문자가 아닌 글자(한글, 결합 문자, 이모지)는 그대로다.
        assert!(matches!(visible("한글 e\u{301} 😀"), Cow::Borrowed(_)));
        let mut h = hit(0, "본문 \u{202e}txt.exe");
        h.path = "/notes/\u{202e}dm.exe".into();
        h.heading_path = vec!["H\u{200d}1".into()];
        let text = response(vec![h]).to_human();
        assert!(
            !text
                .chars()
                .any(|c| get_general_category(c) == GeneralCategory::Format),
            "{text:?}"
        );
        assert!(text.contains("/notes/\\u{202e}dm.exe"));
        assert!(text.contains("[H\\u{200d}1]"));
        assert!(text.contains("    본문 \\u{202e}txt.exe"));
    }

    #[test]
    fn control_characters_are_made_visible() {
        assert_eq!(visible("그대로\t탭\n줄"), "그대로\t탭\n줄");
        assert!(matches!(visible("평범"), Cow::Borrowed(_)));
        assert_eq!(visible("a\u{1b}[31mb"), "a^[[31mb");
        assert_eq!(visible("\u{0}\u{7}\r\u{7f}"), "^@^G^M^?");
        assert_eq!(visible("\u{9b}31m\u{85}"), "M-^[31mM-^E");
        let mut h = hit(0, "첫 줄\u{1b}]0;제목\u{7}\n둘째\r줄");
        h.path = "/notes/\u{1b}[2J.md".into();
        h.heading_path = vec!["H\u{9b}1".into()];
        let text = response(vec![h.clone()]).to_human();
        assert!(
            !text.chars().any(|c| c.is_control() && c != '\n'),
            "{text:?}"
        );
        assert!(text.contains("/notes/^[[2J.md"));
        assert!(text.contains("[HM-^[1]"));
        assert!(text.contains("    첫 줄^[]0;제목^G"));
        assert!(text.contains("    둘째^M줄"));
        // JSON 은 원본 글 그대로다(serde 가 이스케이프한다).
        let json = response(vec![h]).to_json_line().unwrap();
        let back: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back["hits"][0]["snippet"],
            "첫 줄\u{1b}]0;제목\u{7}\n둘째\r줄"
        );
    }
}
