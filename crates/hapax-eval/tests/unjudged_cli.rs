//! `unjudged` 를 실행 파일로 확인한다(합성 qrels·run·질의 파일·조건 파일).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::Digest as _;

fn eval(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hapax-eval"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn write(root: &Path, name: &str, body: &str) -> String {
    let path: PathBuf = root.join(name);
    fs::write(&path, body).unwrap();
    path.to_str().unwrap().to_owned()
}

fn sha256(path: &str) -> String {
    format!("{:x}", sha2::Sha256::digest(fs::read(path).unwrap()))
}

fn fresh(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("hapax-eval-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    root
}

/// 멈췄고, 원인 글이 stderr 에 있고, `out` 이 없다.
fn assert_stopped(output: &Output, needle: &str, out: &Path) {
    assert!(!output.status.success(), "{}", text(&output.stdout));
    assert!(
        text(&output.stderr).contains(needle),
        "{}",
        text(&output.stderr)
    );
    assert!(!out.exists(), "멈추면 --out 이 없어야 한다: {needle}");
}

#[test]
fn unjudged_writes_pairs_and_reports_counts() {
    let root = fresh("unjudged-cli");
    // arm-a 상위 2: q1 a·b, q2 e. arm-b 상위 2: q1 b·c, q2 f·e. (q1, d) 는 3위라 depth 2 밖이다.
    let a = write(
        &root,
        "arm-a.run",
        "q1 Q0 a 1 3 a\nq1 Q0 b 2 2 a\nq1 Q0 d 3 1 a\nq2 Q0 e 1 1 a\n",
    );
    let b = write(
        &root,
        "arm-b.run",
        "q1 Q0 b 1 3 b\nq1 Q0 c 2 2 b\nq2 Q0 f 1 1 b\nq2 Q0 e 2 0 b\n",
    );
    let j1 = write(&root, "dev.qrels", "q1 0 b 0\nq1 0 d 2\n");
    // 같은 쌍이 두 파일에 같은 등급이면 하나로 본다.
    let j2 = write(&root, "extra.qrels", "q2 0 f 1\nq1 0 b 0\n");
    let topics = write(
        &root,
        "topics.tsv",
        "q1\t첫 질의\nq2\t둘째 질의\nq3\t셋째\n",
    );
    let out = root.join("unjudged.tsv");
    let out_s = out.to_str().unwrap();
    let ok = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--qrels",
        &j2,
        "--run",
        &a,
        "--run",
        &b,
        "--depth",
        "2",
        "--topics",
        &topics,
        "--out",
        out_s,
    ]);
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    // `pool --extra` 가 읽는 꼴: 머리 줄 없이 `qid<TAB>docid`, qid·docid 순.
    assert_eq!(fs::read_to_string(&out).unwrap(), "q1\ta\nq1\tc\nq2\te\n");
    let report: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(report["depth"], 2);
    assert_eq!(report["queries"], 3);
    assert_eq!(report["pairs"], 5);
    assert_eq!(report["judged"], 2);
    assert_eq!(report["unjudged"], 3);
    assert_eq!(report["queries_with_unjudged"], 2);
    assert_eq!(report["corpus"], serde_json::Value::Null);
    assert_eq!(report["conditions_checked"], false);
    let runs = report["runs"].as_array().unwrap();
    assert_eq!(runs[0]["run"], "arm-a");
    assert_eq!(runs[0]["condition"], serde_json::Value::Null);
    assert_eq!(
        (
            &runs[0]["unjudged"],
            &runs[0]["unjudged_only"],
            &runs[0]["missing_queries"]
        ),
        (&2.into(), &1.into(), &1.into())
    );
    assert_eq!(
        (
            &runs[1]["top_pairs"],
            &runs[1]["unjudged"],
            &runs[1]["unjudged_only"]
        ),
        (&4.into(), &2.into(), &1.into())
    );
    assert_eq!(runs[0]["sha256"], sha256(&a));
    assert_eq!(runs[1]["sha256"], sha256(&b));
    assert_eq!(report["qrels"][1]["sha256"], sha256(&j2));
    assert_eq!(report["topics"]["sha256"], sha256(&topics));
    let stderr = text(&ok.stderr);
    // run 에 없는 질의(q3)와 조건 파일 없음은 stderr 로 알린다.
    assert!(
        stderr.contains("[arm-a] 1개 — run 에 없는 질의"),
        "{stderr}"
    );
    assert!(stderr.contains("[arm-a] 조건 파일"), "{stderr}");

    // 여기부터 멈추는 경우. 성공한 뒤 멈추면 옛 목록을 지운다(첫 경우가 그것을 본다).
    let narrow = write(&root, "narrow.tsv", "q1\t첫 질의\n");
    let outside = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--run",
        &a,
        "--depth",
        "2",
        "--topics",
        &narrow,
        "--out",
        out_s,
    ]);
    assert_stopped(&outside, "질의 파일 밖 질의가 1개", &out);
    assert!(
        text(&outside.stderr).contains("옛"),
        "{}",
        text(&outside.stderr)
    );

    // 등급이 다른 판정.
    let clash = write(&root, "clash.qrels", "q1 0 d 1\n");
    let conflict = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--qrels",
        &clash,
        "--run",
        &a,
        "--depth",
        "2",
        "--topics",
        &topics,
        "--out",
        out_s,
    ]);
    assert_stopped(&conflict, "(q1, d) 의 등급이", &out);

    // 빈 run.
    let empty = write(&root, "empty.run", "");
    let stopped = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--run",
        &a,
        "--run",
        &empty,
        "--depth",
        "2",
        "--topics",
        &topics,
        "--out",
        out_s,
    ]);
    assert_stopped(&stopped, "[empty] run 에 줄이 없다", &out);

    // --depth 0.
    let zero = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--run",
        &a,
        "--depth",
        "0",
        "--topics",
        &topics,
        "--out",
        out_s,
    ]);
    assert_stopped(&zero, "--depth 는 1 이상", &out);

    // 이름이 겹치는 run.
    let other = root.join("other");
    fs::create_dir_all(&other).unwrap();
    let twin = write(&other, "arm-a.run", "q1 Q0 z 1 1 z\n");
    let twins = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--run",
        &a,
        "--run",
        &twin,
        "--depth",
        "2",
        "--topics",
        &topics,
        "--out",
        out_s,
    ]);
    assert_stopped(&twins, "겹친다", &out);

    // --topics 는 꼭 준다.
    let missing = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--run",
        &a,
        "--depth",
        "2",
        "--out",
        out_s,
    ]);
    assert_stopped(&missing, "--topics", &out);

    // BOM 으로 시작하는 질의 파일.
    let bom = write(&root, "bom.tsv", "\u{FEFF}q1\t첫 질의\nq2\t둘째\n");
    let bommed = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--run",
        &a,
        "--depth",
        "2",
        "--topics",
        &bom,
        "--out",
        out_s,
    ]);
    assert_stopped(&bommed, "BOM", &out);

    // `#` 으로 시작하는 qid(`pool --extra` 가 주석으로 버린다).
    let hashed = write(&root, "hashed.run", "#q1 Q0 a 1 1 h\n");
    let hash = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &j1,
        "--run",
        &hashed,
        "--depth",
        "2",
        "--topics",
        &topics,
        "--out",
        out_s,
    ]);
    assert_stopped(&hash, "`#` 으로 시작한다", &out);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn out_must_not_be_an_input() {
    let root = fresh("unjudged-same");
    let r = write(&root, "r.run", "q1 Q0 a 1 1 r\n");
    let topics = write(&root, "topics.tsv", "q1\tx\n");
    let qrels = write(&root, "j.qrels", "q9 0 z 0\n");
    for input in [&qrels, &r, &topics] {
        let before = fs::read(input).unwrap();
        let same = eval(&[
            "unjudged",
            "--allow-missing-conditions",
            "--qrels",
            &qrels,
            "--run",
            &r,
            "--depth",
            "1",
            "--topics",
            &topics,
            "--out",
            input,
        ]);
        assert!(!same.status.success());
        assert!(
            text(&same.stderr).contains("같은 파일이다"),
            "{}",
            text(&same.stderr)
        );
        // 입력은 그대로다(지우지도 덮어쓰지도 않는다).
        assert_eq!(fs::read(input).unwrap(), before);
    }
    // 다른 경로 표기(`dir/./name`)로 가리켜도 같은 파일이다.
    let dotted = format!("{}/./j.qrels", root.display());
    let same = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &qrels,
        "--run",
        &r,
        "--depth",
        "1",
        "--topics",
        &topics,
        "--out",
        &dotted,
    ]);
    assert!(!same.status.success());
    assert!(fs::read_to_string(&qrels).unwrap().contains("q9 0 z 0"));
    // 임시 파일이 남지 않는다.
    let out = root.join("u.tsv");
    let ok = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &qrels,
        "--run",
        &r,
        "--depth",
        "1",
        "--topics",
        &topics,
        "--out",
        out.to_str().unwrap(),
    ]);
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    let left: Vec<String> = fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp-"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn run_conditions_are_checked() {
    let root = fresh("unjudged-cond");
    let topics = write(&root, "topics.tsv", "q1\tx\nq2\ty\n");
    let topics_sha = sha256(&topics);
    let qrels = write(&root, "j.qrels", "q1 0 a 1\n");
    let a = write(&root, "a.run", "q1 Q0 a 1 2 a\nq1 Q0 b 2 1 a\n");
    let b = write(&root, "b.run", "q2 Q0 c 1 1 b\n");
    let cond = |run: &str, corpus: &str, topics: &str, run_sha: &str| {
        let body = serde_json::json!({
            "condition": {"corpus": corpus, "variant": run},
            "topics_sha256": topics,
            "run_sha256": run_sha,
        });
        fs::write(format!("{run}.cond.json"), body.to_string()).unwrap();
    };
    let out = root.join("u.tsv");
    let out_s = out.to_str().unwrap();
    let go_with = |extra: &[&str]| {
        let base = [
            "unjudged", "--qrels", &qrels, "--run", &a, "--run", &b, "--depth", "2", "--topics",
            &topics, "--out", out_s,
        ];
        eval(&[&base[..], extra].concat())
    };
    let go = || go_with(&[]);
    cond(&a, "notes:s1", &topics_sha, &sha256(&a));
    cond(&b, "notes:s1", &topics_sha, &sha256(&b));
    let ok = go();
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    let report: serde_json::Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(report["corpus"], "notes:s1");
    assert_eq!(report["conditions_checked"], true);
    assert_eq!(report["corpus_expected"], serde_json::Value::Null);
    assert_eq!(report["runs"][0]["condition"]["corpus"], "notes:s1");
    assert!(
        !text(&ok.stderr).contains("조건 파일"),
        "{}",
        text(&ok.stderr)
    );
    // 위 조건 파일은 색인 헤더 checksum 칸이 없는 옛 꼴(W5 전)이다. 그 칸이 있는 조건 파일도 받는다: 한쪽에만 있어도,
    // 팔마다 달라도 견주지 않고 목록도 같다.
    let listed = fs::read(&out).unwrap();
    let add_checksum = |run: &str, digit: &str| {
        let path = format!("{run}.cond.json");
        let mut body: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        body["index_checksum"] = serde_json::json!(digit.repeat(64));
        fs::write(&path, body.to_string()).unwrap();
    };
    add_checksum(&a, "1");
    let mixed = go();
    assert!(mixed.status.success(), "{}", text(&mixed.stderr));
    add_checksum(&b, "2");
    let both = go();
    assert!(both.status.success(), "{}", text(&both.stderr));
    assert_eq!(fs::read(&out).unwrap(), listed);
    let report: serde_json::Value = serde_json::from_slice(&both.stdout).unwrap();
    assert_eq!(report["conditions_checked"], true);
    assert_eq!(report["corpus"], "notes:s1");

    // 질의 파일 sha 가 다르다(글만 고친 질의 파일). 앞서 성공한 목록은 지운다.
    cond(&b, "notes:s1", &"0".repeat(64), &sha256(&b));
    assert_stopped(&go(), "[b] 다른 질의 파일", &out);
    // run 바이트가 조건 파일과 다르다.
    cond(&b, "notes:s1", &topics_sha, &"0".repeat(64));
    assert_stopped(&go(), "[b] run 바이트", &out);
    // 사본이 다르다.
    cond(&b, "notes:s2", &topics_sha, &sha256(&b));
    assert_stopped(&go(), "사본이 다르다", &out);
    // --corpus(pool.json 의 snapshot, `notes:` 없이)가 같으면 통과, 다르면 멈춘다.
    cond(&b, "notes:s1", &topics_sha, &sha256(&b));
    let same = go_with(&["--corpus", "s1"]);
    assert!(same.status.success(), "{}", text(&same.stderr));
    let report: serde_json::Value = serde_json::from_slice(&same.stdout).unwrap();
    assert_eq!(report["corpus_expected"], "notes:s1");
    assert_stopped(&go_with(&["--corpus", "s2"]), "--corpus 는 notes:s2", &out);
    assert_stopped(
        &go_with(&["--corpus", "notes:s1"]),
        "`notes:` 는 붙이지 않는다",
        &out,
    );
    // 조건 파일이 없는 run 은 기본으로 멈춘다(pool 과 같다). 앞서 성공한 목록은 지운다.
    assert!(go().status.success());
    fs::remove_file(format!("{b}.cond.json")).unwrap();
    assert_stopped(&go(), "--allow-missing-conditions", &out);
    // --allow-missing-conditions 면 알리고 넘어가며, 모두 대조하지 못했다고 남긴다.
    let partial = go_with(&["--allow-missing-conditions"]);
    assert!(partial.status.success(), "{}", text(&partial.stderr));
    assert!(text(&partial.stderr).contains("[b] 조건 파일"));
    let report: serde_json::Value = serde_json::from_slice(&partial.stdout).unwrap();
    assert_eq!(report["runs"][1]["condition"], serde_json::Value::Null);
    assert_eq!(report["corpus"], "notes:s1");
    assert_eq!(report["conditions_checked"], false);
    // 넘어간 run 은 --corpus 로도 대조하지 못한다(조건 파일이 있는 a 만 본다).
    let unchecked = go_with(&["--allow-missing-conditions", "--corpus", "s1"]);
    assert!(unchecked.status.success(), "{}", text(&unchecked.stderr));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn unjudged_top_is_what_eval_scores() {
    // 같은 rank 는 파일 순서, score 는 보지 않는다: 순서 c·a·b 라 상위 2 는 c·a.
    let root = fresh("unjudged-ties");
    let r = write(
        &root,
        "tied.run",
        "q1 Q0 a 2 5 t\nq1 Q0 c 1 1 t\nq1 Q0 b 2 5 t\n",
    );
    let topics = write(&root, "topics.tsv", "q1\tx\n");
    let out = root.join("u.tsv");
    let out_s = out.to_str().unwrap();
    let none = write(&root, "none.qrels", "q9 0 z 0\n");
    let listed = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &none,
        "--run",
        &r,
        "--depth",
        "2",
        "--topics",
        &topics,
        "--out",
        out_s,
    ]);
    assert!(listed.status.success(), "{}", text(&listed.stderr));
    assert_eq!(fs::read_to_string(&out).unwrap(), "q1\ta\nq1\tc\n");
    // 목록의 두 문서에 등급을 주면 eval 의 nDCG@2 가 1 이다(eval 이 본 상위 2 와 같다).
    let graded = write(&root, "graded.qrels", "q1 0 a 1\nq1 0 c 1\n");
    let scored = eval(&[
        "eval", "--qrels", &graded, "--run", &r, "-m", "ndcg@2", "--json",
    ]);
    assert!(scored.status.success(), "{}", text(&scored.stderr));
    let report: serde_json::Value = serde_json::from_slice(&scored.stdout).unwrap();
    assert_eq!(report[0]["means"]["nDCG@2"], 1.0);
    // 그 판정을 주면 판정 없는 쌍이 없다.
    let done = eval(&[
        "unjudged",
        "--allow-missing-conditions",
        "--qrels",
        &graded,
        "--run",
        &r,
        "--depth",
        "2",
        "--topics",
        &topics,
        "--out",
        out_s,
    ]);
    assert!(done.status.success());
    assert_eq!(fs::read_to_string(&out).unwrap(), "");
    fs::remove_dir_all(&root).unwrap();
}

/// 표준 출력 쓰기가 실패해도(`/dev/full`: 쓰기마다 ENOSPC) 방금 쓴 목록은 남고, "옛 … 지웠다"는 나오지 않는다.
#[cfg(target_os = "linux")]
#[test]
fn failed_stdout_keeps_the_new_list() {
    let root = fresh("unjudged-full");
    let r = write(&root, "r.run", "q1 Q0 a 1 1 r\n");
    let topics = write(&root, "topics.tsv", "q1\tx\n");
    let qrels = write(&root, "j.qrels", "q9 0 z 0\n");
    let out = root.join("u.tsv");
    // 옛 목록이 있어도 새 목록으로 바뀐다.
    fs::write(&out, "q0\told\n").unwrap();
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_hapax-eval"))
        .args([
            "unjudged",
            "--allow-missing-conditions",
            "--qrels",
            &qrels,
            "--run",
            &r,
            "--depth",
            "1",
            "--topics",
            &topics,
            "--out",
            out.to_str().unwrap(),
        ])
        .stdout(full)
        .output()
        .unwrap();
    assert!(!output.status.success(), "표준 출력 오류는 오류로 낸다");
    assert_eq!(fs::read_to_string(&out).unwrap(), "q1\ta\n");
    assert!(
        !text(&output.stderr).contains("지웠다"),
        "{}",
        text(&output.stderr)
    );
    fs::remove_dir_all(&root).unwrap();
}
