//! 응답: 한 줄 JSON(`--json`, 64 KiB 상한)과 사람용 출력.
//!
//! 사람용 출력은 터미널에 그대로 나가므로 노트 글·헤딩·경로의 제어 문자를 보이는 꼴로 바꾼다([`visible`]).
//! JSON 은 serde 가 제어 문자를 이스케이프하므로 글을 바꾸지 않는다(snippet 이 원본 바이트 그대로라는 계약).

use std::borrow::Cow;
use std::fmt::Write as _;

use anyhow::Result;
use serde::Serialize;

use crate::query::HitOut;
use crate::store::StaleReport;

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
    /// 이번 호출에서 재색인했다(`--refresh auto`).
    pub refreshed: bool,
    /// `--refresh never` 로 낡은 색인을 썼으면 낡은 정도, 아니면 null. hit 의 `stale`(그 파일이 색인 뒤 바뀌었나)과
    /// 다른 것이라 이름을 달리 둔다.
    pub index_stale: Option<StaleReport>,
    pub took_ms: f64,
    /// 64 KiB 상한 때문에 뒤쪽 hit 를 버렸다.
    pub truncated: bool,
    pub hits: Vec<HitOut>,
}

/// 제어 문자를 `cat -v` 꼴로 바꾼다. `\n`·`\t` 는 둔다. C0 은 `^@`–`^_`, DEL 은 `^?`, C1(U+0080–U+009F)은
/// `M-^@`–`M-^_` 다. 터미널 이스케이프(`ESC [ …`)가 화면을 바꾸지 못하게 한다.
pub fn visible(text: &str) -> Cow<'_, str> {
    let control = |c: char| c.is_control() && c != '\n' && c != '\t';
    if !text.chars().any(control) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c as u32 {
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
    /// 개행까지 [`MAX_RESPONSE_BYTES`] 이하인 한 줄 JSON. 넘으면 뒤쪽 hit 부터 버리고 `truncated` 를 켠다.
    pub fn to_json_line(mut self) -> Result<String> {
        self.took_ms = (self.took_ms * 10.0).round() / 10.0;
        loop {
            let mut line = serde_json::to_string(&self)?;
            line.push('\n');
            if line.len() <= MAX_RESPONSE_BYTES || self.hits.is_empty() {
                anyhow::ensure!(
                    line.len() <= MAX_RESPONSE_BYTES,
                    "hit 없이도 응답이 {} 바이트다",
                    line.len()
                );
                return Ok(line);
            }
            self.hits.pop();
            self.truncated = true;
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
            index_stale: None,
            took_ms: 1.234,
            truncated: false,
            hits,
        }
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
