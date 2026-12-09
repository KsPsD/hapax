//! 시험 공용 도우미.

use std::path::Path;
use std::process::{Command, Stdio};

/// 시험용 실행 파일(가짜 `claude`·`vault-search` 등)을 `contents` 로 쓰고 실행 권한을 준다.
///
/// 이 프로세스가 쓰기 fd 를 열면, 그동안 다른 시험 스레드가 fork 한 자식이 그 fd 를 exec 전까지 쥐고 있어 이
/// 파일을 실행할 때 ETXTBSY(Text file busy)가 날 수 있다(병렬 시험에서 한 번 났다). 그래서 쓰기는 다른
/// 프로세스(`sh`)가 하고, 그 프로세스가 끝난 뒤에 돌아온다.
#[cfg(unix)]
pub fn write_executable(path: &Path, contents: &str) {
    use std::io::Write as _;
    let mut child = Command::new("sh")
        .args(["-c", "cat > \"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(contents.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}
