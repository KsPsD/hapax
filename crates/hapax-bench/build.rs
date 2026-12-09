//! 분석에 관여하는 의존성(tantivy·lindera·유니코드 범주표)의 판을 워크스페이스 Cargo.lock 에서 읽어
//! `HAPAX_ANALYSIS_DEPS` 로 넘긴다. 색인 조건의 분석 지문에 들어가, 이 판들이 바뀌면 낡은 색인을 쓰지 않게 한다.

use std::fs;
use std::path::Path;

fn main() {
    let manifest =
        std::env::var("CARGO_MANIFEST_DIR").expect("cargo 가 CARGO_MANIFEST_DIR 을 준다");
    let lock = Path::new(&manifest).join("../../Cargo.lock");
    println!("cargo:rerun-if-changed={}", lock.display());
    let text = fs::read_to_string(&lock)
        .unwrap_or_else(|e| panic!("{} 를 읽지 못했다: {e}", lock.display()));
    let mut deps = Vec::new();
    let mut name: Option<&str> = None;
    for line in text.lines() {
        if let Some(value) = quoted(line, "name = ") {
            name = Some(value);
        } else if let (Some(package), Some(version)) = (name, quoted(line, "version = ")) {
            if package.starts_with("tantivy")
                || package.starts_with("lindera")
                || package == "unicode-general-category"
            {
                deps.push(format!("{package} {version}"));
            }
            name = None;
        }
    }
    deps.sort();
    assert!(
        deps.iter().any(|d| d.starts_with("tantivy "))
            && deps.iter().any(|d| d.starts_with("lindera ")),
        "Cargo.lock 에서 tantivy·lindera 판을 찾지 못했다"
    );
    println!("cargo:rustc-env=HAPAX_ANALYSIS_DEPS={}", deps.join(";"));
}

fn quoted<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.strip_prefix(key)?.strip_prefix('"')?.strip_suffix('"')
}
