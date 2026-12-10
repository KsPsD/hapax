//! hapax 검색 CLI(`hapax`)의 본체. 데몬 없이 바이너리 하나와 말뭉치별 색인 파일로 돈다.
//!
//! - [`arm`]: CLI 가 내놓는 arm(ws·m·m-mixed).
//! - [`paths`]: 설정·캐시 위치, 이름으로 말뭉치 설정 적재.
//! - [`guard`]: 말뭉치 루트 안의 정규 파일만 읽기(링크·루트 밖 막기).
//! - [`manifest`]: 색인이 무엇으로 만들어졌는지의 기록과 지금 폴더와의 차이(stat 만).
//! - [`store`]: 신선도 판정, 잠금 아래 재색인, `auto`·`never`.
//! - [`query`]: 검색, hit 마다 파일 신선도·snippet·헤딩 경로·explain.
//! - [`snippet`]: snippet 창과 헤딩 경로.
//! - [`secret`]: 출력 쪽 비밀 줄 판정(줄 문맥 포함). snippet·헤딩 경로·색인 글에 같이 쓴다.
//! - [`output`]: 한 줄 JSON(64 KiB 상한)과 사람용 출력.
//! - [`run`]: 검색 요청 한 번(신선도 확인·재색인·검색·응답). CLI 와 MCP 서버가 같이 부른다.
//! - [`mcp`]: 검색 도구 하나를 내는 stdio MCP 서버.

/// 안내·경고를 stderr 에 한 줄 쓴다. 글은 `eprintln!` 과 같고, 쓰기에 실패하면 버린다(`eprintln!` 은 panic 이다).
/// 읽는 쪽이 stderr 를 닫아도 검색과 MCP 서버가 계속 돌아야 한다.
macro_rules! note {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

pub mod arm;
pub mod guard;
pub mod manifest;
pub mod mcp;
pub mod output;
pub mod paths;
pub mod query;
pub mod run;
pub mod secret;
pub mod snippet;
pub mod store;
pub mod timing;
