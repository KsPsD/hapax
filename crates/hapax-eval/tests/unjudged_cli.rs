//! `unjudged` 를 실행 파일로 확인한다(합성 qrels·run·질의 파일).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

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

#[test]
fn unjudged_writes_pairs_and_reports_counts() {
    let root = std::env::temp_dir().join(format!("hapax-eval-unjudged-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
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
        "unjudged", "--qrels", &j1, "--qrels", &j2, "--run", &a, "--run", &b, "--depth", "2",
        "--topics", &topics, "--out", out_s,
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
    let runs = report["runs"].as_array().unwrap();
    assert_eq!(runs[0]["run"], "arm-a");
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
    // 입력 sha256 은 파일 바이트의 sha256 이다(빈 바이트열이 아님을 보려고 길이와 서로 다름만 본다).
    let sha = |v: &serde_json::Value| v["sha256"].as_str().unwrap().to_owned();
    assert_eq!(sha(&runs[0]).len(), 64);
    assert_ne!(sha(&runs[0]), sha(&runs[1]));
    assert_eq!(report["qrels"].as_array().unwrap().len(), 2);
    assert_eq!(sha(&report["topics"]).len(), 64);
    // run 에 없는 질의(q3)는 stderr 로 알린다.
    assert!(
        text(&ok.stderr).contains("[arm-a] 1개 — run 에 없는 질의"),
        "{}",
        text(&ok.stderr)
    );

    // 질의 파일 밖 qid 가 있는 run 은 멈춘다.
    let narrow = write(&root, "narrow.tsv", "q1\t첫 질의\n");
    fs::remove_file(&out).unwrap();
    let outside = eval(&[
        "unjudged", "--qrels", &j1, "--run", &a, "--depth", "2", "--topics", &narrow, "--out",
        out_s,
    ]);
    assert!(!outside.status.success());
    assert!(
        text(&outside.stderr).contains("질의 파일 밖 질의가 1개"),
        "{}",
        text(&outside.stderr)
    );
    assert!(!out.exists(), "멈추면 쓰지 않는다");

    // 등급이 다른 판정은 멈춘다.
    let clash = write(&root, "clash.qrels", "q1 0 d 1\n");
    let conflict = eval(&[
        "unjudged", "--qrels", &j1, "--qrels", &clash, "--run", &a, "--depth", "2", "--out", out_s,
    ]);
    assert!(!conflict.status.success());
    assert!(
        text(&conflict.stderr).contains("(q1, d) 의 등급이"),
        "{}",
        text(&conflict.stderr)
    );

    // 빈 run 은 멈춘다.
    let empty = write(&root, "empty.run", "");
    let stopped = eval(&[
        "unjudged", "--qrels", &j1, "--run", &a, "--run", &empty, "--depth", "2", "--out", out_s,
    ]);
    assert!(!stopped.status.success());
    assert!(text(&stopped.stderr).contains("[empty] run 에 줄이 없다"));

    // --depth 0 과 이름이 겹치는 run 도 멈춘다.
    let zero = eval(&[
        "unjudged", "--qrels", &j1, "--run", &a, "--depth", "0", "--out", out_s,
    ]);
    assert!(!zero.status.success());
    let other = root.join("other");
    fs::create_dir_all(&other).unwrap();
    let twin = write(&other, "arm-a.run", "q1 Q0 z 1 1 z\n");
    let twins = eval(&[
        "unjudged", "--qrels", &j1, "--run", &a, "--run", &twin, "--depth", "2", "--out", out_s,
    ]);
    assert!(!twins.status.success());
    assert!(text(&twins.stderr).contains("겹친다"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn unjudged_top_is_what_eval_scores() {
    // 같은 rank 는 파일 순서, score 는 보지 않는다: 순서 c·a·b 라 상위 2 는 c·a.
    let root =
        std::env::temp_dir().join(format!("hapax-eval-unjudged-ties-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let r = write(
        &root,
        "tied.run",
        "q1 Q0 a 2 5 t\nq1 Q0 c 1 1 t\nq1 Q0 b 2 5 t\n",
    );
    let out = root.join("u.tsv");
    let none = write(&root, "none.qrels", "q9 0 z 0\n");
    let listed = eval(&[
        "unjudged",
        "--qrels",
        &none,
        "--run",
        &r,
        "--depth",
        "2",
        "--out",
        out.to_str().unwrap(),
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
        "--qrels",
        &graded,
        "--run",
        &r,
        "--depth",
        "2",
        "--out",
        out.to_str().unwrap(),
    ]);
    assert!(done.status.success());
    assert_eq!(fs::read_to_string(&out).unwrap(), "");
    fs::remove_dir_all(&root).unwrap();
}
