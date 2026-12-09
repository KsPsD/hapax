//! 말뭉치 루트 안의 정규 파일만 읽는다.
//!
//! 걷기는 심볼릭 링크를 따라가지 않는다. 그런데 걷기와 읽기 사이, 또는 색인과 hit 읽기 사이에 파일이나 그 위 폴더가
//! 링크로 바뀌면 `root.join(상대 경로)` 를 그냥 열 때 루트 밖 파일을 읽게 된다. [`Root::read`] 는 다음을 모두 본다.
//!
//! 1. 상대 경로가 평범하다([`plain_relative`]: `..`·절대 경로·빈 칸이 없다).
//! 2. 마지막 칸이 링크가 아닌 정규 파일이다(`symlink_metadata`).
//! 3. 부모 폴더를 `canonicalize` 한 것이 루트를 `canonicalize` 한 것 아래다(중간 폴더 링크를 막는다).
//! 4. (유닉스) 연 파일의 (dev, ino)가 2 에서 본 것과 같다(확인과 열기 사이에 링크로 바뀐 경우를 막는다).
//!
//! 3 의 결과는 폴더마다 기억한다(재색인이 같은 폴더의 파일을 잇달아 읽는다).
//!
//! 남은 경쟁 창이 있다.
//!
//! - 한 `Root` 가 살아 있는 동안(재색인 몇 초, 질의 한 번) 이미 확인한 폴더가 링크로 바뀌면 그 아래 파일은 다시
//!   확인하지 않고 읽는다.
//! - 3 의 확인과 `open` 사이에 부모 폴더를 바꾸면 4 의 (dev, ino) 대조로도 잡지 못한다(마지막 칸만 본다).
//!
//! 위협 모델은 말뭉치 안에 있는 링크(사용자가 만든 것, 동기화 도구가 옮겨 온 것)다. 같은 사용자의 다른 프로세스가
//! 읽는 도중에 폴더를 바꾸는 공격은 아니다. 그 프로세스는 이미 같은 권한으로 루트 밖 파일을 읽을 수 있다. 이 창까지
//! 닫으려면 폴더 칸마다 `openat` + `O_NOFOLLOW` 로 열어야 한다.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

/// 상대 경로가 평범한가: `/` 로 나눈 칸이 모두 비어 있지 않은 보통 이름이다(`..`·`.`·빈 칸·루트·드라이브가 없다).
/// 걷기가 만드는 상대 경로는 늘 이 꼴이다.
pub fn plain_relative(relative: &str) -> bool {
    !relative.is_empty()
        && relative
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
        && Path::new(relative)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// 말뭉치 루트.
pub struct Root {
    path: PathBuf,
    canonical: PathBuf,
    /// 부모 폴더 → 루트 안인가. `Root` 가 살아 있는 동안 다시 확인하지 않는다(모듈 설명의 "남은 경쟁 창").
    checked: HashMap<PathBuf, bool>,
}

fn refused(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why.to_owned())
}

impl Root {
    pub fn new(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            canonical: fs::canonicalize(path)?,
            checked: HashMap::new(),
        })
    }

    /// 루트 아래 `relative` 의 정규 파일을 읽는다. 위 규칙 가운데 하나라도 어기면 오류다.
    pub fn read(&mut self, relative: &str) -> io::Result<Vec<u8>> {
        if !plain_relative(relative) {
            return Err(refused("평범한 상대 경로가 아니다"));
        }
        let path = self.path.join(relative);
        let meta = fs::symlink_metadata(&path)?;
        if !meta.file_type().is_file() {
            return Err(refused("정규 파일이 아니다"));
        }
        let parent = path.parent().ok_or_else(|| refused("부모 폴더가 없다"))?;
        let inside = match self.checked.get(parent) {
            Some(&inside) => inside,
            None => {
                let inside = fs::canonicalize(parent)?.starts_with(&self.canonical);
                self.checked.insert(parent.to_path_buf(), inside);
                inside
            }
        };
        if !inside {
            return Err(refused("루트 밖이다"));
        }
        let mut file = File::open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let opened = file.metadata()?;
            if (opened.dev(), opened.ino()) != (meta.dev(), meta.ino()) {
                return Err(refused("확인한 파일과 연 파일이 다르다"));
            }
        }
        let mut bytes = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_relative_paths() {
        for ok in ["a.md", "a/b.md", "가/나.md", "a..b.md"] {
            assert!(plain_relative(ok), "{ok}");
        }
        for bad in [
            "",
            "../a.md",
            "a/../b.md",
            "/abs.md",
            "./a.md",
            "a/./b.md",
            "a//b.md",
            "a/",
        ] {
            assert!(!plain_relative(bad), "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn reads_only_regular_files_inside_the_root() {
        use std::os::unix::fs::symlink;
        let base = std::env::temp_dir().join(format!("hapax-cli-guard-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("notes");
        let outside = base.join("outside");
        fs::create_dir_all(root.join("d")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(root.join("a.md"), "안").unwrap();
        fs::write(root.join("d/b.md"), "안쪽 폴더").unwrap();
        fs::write(outside.join("o.md"), "밖").unwrap();
        symlink(outside.join("o.md"), root.join("link.md")).unwrap();
        symlink(&outside, root.join("linkdir")).unwrap();
        // 루트 자체가 링크여도 된다(정규화한 루트와 견준다).
        symlink(&root, base.join("root-link")).unwrap();
        for top in [root.clone(), base.join("root-link")] {
            let mut r = Root::new(&top).unwrap();
            assert_eq!(r.read("a.md").unwrap(), "안".as_bytes());
            assert_eq!(r.read("d/b.md").unwrap(), "안쪽 폴더".as_bytes());
            assert!(r.read("link.md").is_err(), "마지막 칸 링크");
            assert!(r.read("linkdir/o.md").is_err(), "중간 폴더 링크");
            assert!(r.read("../outside/o.md").is_err(), "..");
            assert!(r.read("d").is_err(), "폴더");
            assert!(r.read("없음.md").is_err());
        }
        // 폴더를 링크로 바꾸면(기억한 결과가 없는 새 Root) 막는다.
        fs::remove_dir_all(root.join("d")).unwrap();
        symlink(&outside, root.join("d")).unwrap();
        fs::write(outside.join("b.md"), "밖의 b").unwrap();
        assert!(Root::new(&root).unwrap().read("d/b.md").is_err());
        fs::remove_dir_all(&base).unwrap();
    }
}
