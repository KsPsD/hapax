//! `ab-run` 을 실제 프로세스로 띄워 신호를 보낸다(Linux): SIGTERM 은 도는 실행을 그룹째 끝내고 종료 코드 143 으로
//! 멈춘다. 물려받은 SIGHUP 무시는 그대로 둔다. `kill -9` 로 `ab-run` 이 죽어도 자식 `claude` 는 남지 않는다. b-mcp
//! 색인을 준비하는 동안의 Ctrl-C 도 오류(1)가 아니라 멈춤(130)이다.
#![cfg(target_os = "linux")]

use std::fs;
use std::io::Write as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

/// 가짜 claude: 판을 묻으면 답하고, `mode` 가 `sleep` 이면 자식 하나를 띄워 머문다(자기와 자식의 pid 를 `pids` 에
/// 적는다). `ok` 면 a 조건 init 과 답을 낸다. `@DIR@` 는 시험 폴더로 바꾼다(ab-run 은 이 파일을 출력 폴더
/// `bin/claude` 로 복사해 띄운다).
const FAKE_CLAUDE: &str = r##"#!/bin/sh
d='@DIR@'
[ "$1" = "--version" ] && { echo "9.9.9 (Claude Code)"; exit 0; }
cat > /dev/null
if [ "$(cat "$d/mode")" = sleep ]; then sleep 30 & echo "$$ $!" > "$d/pids"; wait; exit 0; fi
printf '{"type":"system","subtype":"init","cwd":"%s","tools":["Read","Grep","Glob"],"mcp_servers":[],"model":"claude-fake","permissionMode":"dontAsk","claude_code_version":"9.9.9","plugins":[]}\n' "$(pwd -P)"
echo '{"type":"assistant","message":{"id":"m1","usage":{"input_tokens":1,"output_tokens":1},"content":[{"type":"text","text":"ANSWER: a.md"}]}}'
echo '{"type":"result","subtype":"success","is_error":false,"api_error_status":null,"result":"ANSWER: a.md","total_cost_usd":0.1,"usage":{"input_tokens":1,"output_tokens":1}}'
"##;

/// 가짜 hapax: `status` 에는 색인 없는 m-mixed 팔을 답하고, `index` 에서는 pid 를 적고 머문다.
const FAKE_HAPAX: &str = r##"#!/bin/sh
d='@DIR@'
case "$1" in
  status) echo '{"arms":[{"arm":"m-mixed","index":false,"fresh":false,"problem":null,"stale":null}]}' ;;
  index) echo $$ > "$d/index.pid"; exec sleep 30 ;;
esac
"##;

/// 쓰기는 다른 프로세스가 한다(병렬 시험의 ETXTBSY 를 피한다).
fn write_executable(path: &Path, contents: &str) {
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

struct Setup {
    dir: PathBuf,
}

impl Setup {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("hapax-ab-signals-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let tree = dir.join("export/tree");
        fs::create_dir_all(&tree).unwrap();
        let content = "가\n";
        fs::write(tree.join("a.md"), content).unwrap();
        // `notes::tree_fingerprint` 와 같은 지문(상대 경로, 0, 길이 8바이트, 내용).
        let mut hasher = Sha256::new();
        hasher.update(b"a.md");
        hasher.update([0u8]);
        hasher.update((content.len() as u64).to_le_bytes());
        hasher.update(content.as_bytes());
        let meta = serde_json::json!({
            "corpus": "c", "snapshot": "s", "tree": format!("{:x}", hasher.finalize()),
            "files": 1, "bytes": content.len(),
        });
        fs::write(dir.join("export/export.json"), meta.to_string()).unwrap();
        fs::write(dir.join("tasks.tsv"), "p1\t첫 질문\np2\t둘째 질문\n").unwrap();
        let baked = |text: &str| text.replace("@DIR@", &dir.to_string_lossy());
        write_executable(&dir.join("fake-claude"), &baked(FAKE_CLAUDE));
        write_executable(&dir.join("fake-hapax"), &baked(FAKE_HAPAX));
        Self { dir }
    }

    fn mode(&self, mode: &str) {
        fs::write(self.dir.join("mode"), mode).unwrap();
    }

    fn out(&self) -> PathBuf {
        self.dir.join("out")
    }

    /// `ab-run` 명령(a 조건만, 과제 둘을 차례로). `ignore_hup` 이면 SIGHUP 을 무시한 채로 띄운다(`nohup` 처럼).
    fn spawn(&self, ignore_hup: bool) -> Child {
        self.command(ignore_hup, "a").spawn().unwrap()
    }

    fn command(&self, ignore_hup: bool, arm: &str) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hapax-bench"));
        command
            .args(["ab-run", "--arm", arm, "--model", "haiku", "--reps", "1"])
            .arg("--export")
            .arg(self.dir.join("export"))
            .arg("--tasks")
            .arg(self.dir.join("tasks.tsv"))
            .arg("--claude")
            .arg(self.dir.join("fake-claude"))
            // 상대 경로로 준다(ab-run 이 풀어 쓴다).
            .args(["--out", "out"])
            .current_dir(&self.dir)
            .stdout(Stdio::null())
            .stderr(fs::File::create(self.dir.join("stderr.txt")).unwrap());
        if ignore_hup {
            // SAFETY: fork 뒤 exec 전에 신호 처리만 바꾼다.
            unsafe {
                command.pre_exec(|| {
                    libc::signal(libc::SIGHUP, libc::SIG_IGN);
                    Ok(())
                });
            }
        }
        command
    }

    /// 가짜 claude 가 머물기 시작하면 그 pid 들.
    fn wait_pids(&self) -> Vec<i32> {
        let path = self.dir.join("pids");
        let deadline = Instant::now() + Duration::from_secs(30);
        while !path.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(300));
        fs::read_to_string(&path)
            .unwrap()
            .split_whitespace()
            .map(|pid| pid.parse().unwrap())
            .collect()
    }

    fn stderr(&self) -> String {
        fs::read_to_string(self.dir.join("stderr.txt")).unwrap_or_default()
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn signal(pid: u32, signal: i32) {
    // SAFETY: 이 시험이 띄운 프로세스에만 보낸다.
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}

fn wait_for(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 프로세스가 없거나 좀비다(거두는 쪽이 늦으면 잠깐 좀비로 남는다).
fn gone(pid: i32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z')),
        Err(_) => true,
    }
}

fn all_gone(pids: &[i32]) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pids.iter().all(|&pid| gone(pid)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    pids.iter().all(|&pid| gone(pid))
}

fn meta_names(out: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(out)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".meta.json"))
        .collect();
    names.sort();
    names
}

#[test]
fn sigterm_stops_the_group_with_exit_143_and_resumes() {
    let setup = Setup::new("term");
    setup.mode("sleep");
    let mut child = setup.spawn(false);
    let pids = setup.wait_pids();
    signal(child.id(), libc::SIGTERM);
    let status = wait_for(&mut child, Duration::from_secs(15)).expect("멈추지 않았다");
    assert_eq!(status.code(), Some(143), "{}", setup.stderr());
    assert!(all_gone(&pids), "{pids:?}");
    // 끊긴 시도는 실패 기록(끊김)으로 남고, 끝난 실행 기록은 없다. 두 번째 과제는 띄우지 않았다.
    let names = meta_names(&setup.out());
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].ends_with(".a.failed-1.meta.json"), "{names:?}");
    let log: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(setup.out().join(&names[0])).unwrap()).unwrap();
    assert_eq!(log["failure_kind"], "interrupted");
    assert!(setup.stderr().contains("SIGTERM"), "{}", setup.stderr());
    // 같은 명령으로 이어 간다.
    setup.mode("ok");
    let mut resumed = setup.spawn(false);
    let status = wait_for(&mut resumed, Duration::from_secs(30)).expect("끝나지 않았다");
    assert!(status.success(), "{}", setup.stderr());
    assert_eq!(meta_names(&setup.out()).len(), 3);
}

#[test]
fn inherited_sighup_ignore_is_kept() {
    let setup = Setup::new("hup");
    setup.mode("sleep");
    let mut child = setup.spawn(true);
    let pids = setup.wait_pids();
    signal(child.id(), libc::SIGHUP);
    std::thread::sleep(Duration::from_millis(800));
    assert!(child.try_wait().unwrap().is_none(), "SIGHUP 에 멈췄다");
    assert!(!gone(pids[0]), "SIGHUP 에 자식이 끝났다");
    assert!(
        setup.stderr().contains(&format!("신호 {}", libc::SIGHUP)),
        "{}",
        setup.stderr()
    );
    signal(child.id(), libc::SIGINT);
    let status = wait_for(&mut child, Duration::from_secs(15)).expect("멈추지 않았다");
    assert_eq!(status.code(), Some(130), "{}", setup.stderr());
    assert!(all_gone(&pids), "{pids:?}");
}

#[test]
fn sigkill_of_ab_run_takes_the_child_claude_down() {
    let setup = Setup::new("kill");
    setup.mode("sleep");
    let mut child = setup.spawn(false);
    let pids = setup.wait_pids();
    signal(child.id(), libc::SIGKILL);
    let status = wait_for(&mut child, Duration::from_secs(5)).expect("죽지 않았다");
    assert_eq!(status.code(), None);
    // 자식 claude 는 PR_SET_PDEATHSIG 로 SIGKILL 을 받는다. 그 자식(손자)은 claude 가 정리할 일이라 여기서 치운다.
    assert!(all_gone(&pids[..1]), "{pids:?}");
    // SAFETY: 이 시험의 가짜 claude 가 띄운 sleep 이다.
    unsafe {
        libc::kill(pids[1], libc::SIGKILL);
    }
    // 이어 가면 조건 기록 없이 남은 출력을 끊긴 실행으로 옮기고 다시 돈다.
    setup.mode("ok");
    let mut resumed = setup.spawn(false);
    let status = wait_for(&mut resumed, Duration::from_secs(30)).expect("끝나지 않았다");
    assert!(status.success(), "{}", setup.stderr());
    let names = meta_names(&setup.out());
    assert_eq!(names.len(), 3, "{names:?}");
    let cut = names
        .iter()
        .find(|name| name.contains(".failed-1."))
        .unwrap();
    let log: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(setup.out().join(cut)).unwrap()).unwrap();
    assert_eq!(log["failure_kind"], "interrupted");
}

/// MCP 검색 색인(b-mcp 준비)을 만드는 동안 터미널 Ctrl-C(그룹 전체에 SIGINT)를 받으면 자식 `hapax index` 도 끝나고, ab-run 은
/// 준비 실패(1)가 아니라 멈춤(130)으로 끝난다.
#[test]
fn ctrl_c_during_index_preparation_exits_130() {
    let setup = Setup::new("prep");
    let mut command = setup.command(false, "b-mcp");
    command.arg("--hapax").arg(setup.dir.join("fake-hapax"));
    // 터미널처럼 ab-run 을 자기 프로세스 그룹의 우두머리로 띄우고 그룹 전체에 보낸다.
    command.process_group(0);
    let mut child = command.spawn().unwrap();
    let pid_file = setup.dir.join("index.pid");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !pid_file.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    let index_pid: i32 = fs::read_to_string(&pid_file)
        .expect("hapax index 가 돌지 않았다")
        .trim()
        .parse()
        .unwrap();
    // SAFETY: 이 시험이 띄운 프로세스 그룹에만 보낸다.
    assert_eq!(unsafe { libc::kill(-(child.id() as i32), libc::SIGINT) }, 0);
    let status = wait_for(&mut child, Duration::from_secs(15)).expect("멈추지 않았다");
    assert_eq!(status.code(), Some(130), "{}", setup.stderr());
    assert!(
        setup.stderr().contains("멈춤: 준비 중에 신호 2"),
        "{}",
        setup.stderr()
    );
    assert!(all_gone(&[index_pid]), "{index_pid}");
    // claude 는 띄우지 않았다.
    assert!(meta_names(&setup.out()).is_empty());
}
