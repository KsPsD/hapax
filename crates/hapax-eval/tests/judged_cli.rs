//! `disagree`·`median --judged` 의 판정 폴더 검사를 실행 파일로 확인한다(합성 판정 폴더).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// `hapax-bench judge` 출력 폴더 꼴: `all.qrels` 와 판정 조건이 든 `summary.json`.
fn folder(root: &Path, name: &str, model: &str, qrels: &str, pending: usize) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("all.qrels"), qrels).unwrap();
    let summary = serde_json::json!({
        "model": model, "models": [format!("claude-{model}")], "rubric": "r", "flags": "f",
        "cli_versions": ["1.0"], "env": "allowlist", "excerpt": "v2", "snapshot": "s",
        "pool_json_sha256": "pj", "pool_tsv_sha256": "pt", "like": null,
        "judged": 1, "pending": pending, "pairs": qrels.lines().count(),
        "queries": [{"qid": "q1", "prompt": "p1"}],
    });
    fs::write(dir.join("summary.json"), summary.to_string()).unwrap();
    dir
}

fn eval(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hapax-eval"))
        .args(args)
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn judged_folders_must_be_two_judges_and_fully_judged() {
    let root = std::env::temp_dir().join(format!("hapax-eval-judged-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let a = folder(&root, "a", "opus", "q1 0 a 2\nq1 0 b 0\n", 0);
    let b = folder(&root, "b", "haiku", "q1 0 a 2\nq1 0 b 1\n", 0);
    let path = |p: &PathBuf| p.to_str().unwrap().to_owned();
    let (a, b) = (path(&a), path(&b));
    let out = path(&root.join("split.tsv"));
    let ok = eval(&["disagree", "--judged", &a, "--judged", &b, "--out", &out]);
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    assert!(text(&ok.stdout).starts_with("쌍 2 · 갈린 쌍 1"));
    assert!(!text(&ok.stdout).contains("pending"));

    // 같은 폴더를 A·B 로 두 번 주면 멈춘다(disagree·median 모두).
    let twice = eval(&["disagree", "--judged", &a, "--judged", &a, "--out", &out]);
    assert!(!twice.status.success());
    assert!(text(&twice.stderr).contains("같은 판정자의 판정이다"));
    assert!(text(&twice.stderr).contains("hapax-eval agree"));
    let merged = path(&root.join("merged.qrels"));
    let twice = eval(&["median", "--judged", &a, "--judged", &a, "--out", &merged]);
    assert!(!twice.status.success());
    assert!(text(&twice.stderr).contains("같은 판정자의 판정이다"));

    // 덜 판정한 질의가 있으면 멈춘다. --allow-pending 이면 진행하되 폴더별 수를 표준 출력에 쓴다.
    let pa = path(&folder(&root, "pa", "opus", "q1 0 a 2\nq1 0 b 0\n", 1));
    // 등급은 같고(갈린 쌍 0 이라 셋째 판정 없이 합친다) 줄 순서만 다르다.
    let pb = path(&folder(&root, "pb", "haiku", "q1 0 b 0\nq1 0 a 2\n", 1));
    let stopped = eval(&["median", "--judged", &pa, "--judged", &pb, "--out", &merged]);
    assert!(!stopped.status.success());
    assert!(text(&stopped.stderr).contains("pending: A 1 · B 1"));
    assert!(!Path::new(&merged).exists(), "멈추면 쓰지 않는다");
    let args = ["--judged", &pa, "--judged", &pb, "--allow-pending"];
    let allowed = eval(&[&["median"][..], &args, &["--out", &merged]].concat());
    assert!(allowed.status.success(), "{}", text(&allowed.stderr));
    assert!(
        text(&allowed.stdout).contains("덜 판정한 질의(pending): A 1 · B 1"),
        "{}",
        text(&allowed.stdout)
    );
    let meta = fs::read_to_string(format!("{merged}.meta.json")).unwrap();
    assert!(meta.contains("\"allow_pending\": true"), "{meta}");
    let allowed = eval(&[&["disagree"][..], &args, &["--out", &out]].concat());
    assert!(text(&allowed.stdout).contains("덜 판정한 질의(pending): A 1 · B 1"));

    // --allow-pending 은 판정 폴더(--judged)에만 뜻이 있다.
    let qa = format!("{pa}/all.qrels");
    let qb = format!("{pb}/all.qrels");
    let bare = eval(&[
        "disagree",
        "--qrels",
        &qa,
        "--qrels",
        &qb,
        "--allow-pending",
        "--out",
        &out,
    ]);
    assert!(!bare.status.success());
    assert!(text(&bare.stderr).contains("--allow-pending 은 판정 폴더(--judged)에만"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn third_judge_must_differ_from_a_and_b() {
    let root = std::env::temp_dir().join(format!("hapax-eval-third-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let path = |p: PathBuf| p.to_str().unwrap().to_owned();
    // A·B 는 (q1, b) 에서 갈린다(0 · 1).
    let a = path(folder(&root, "a", "opus", "q1 0 a 2\nq1 0 b 0\n", 0));
    let b = path(folder(&root, "b", "haiku", "q1 0 a 2\nq1 0 b 1\n", 0));
    // 셋째 판정: 갈린 쌍만 든 묶음(`pool --like` 로 A 의 묶음을 가리킨다).
    let third = |name: &str, model: &str| {
        let dir = folder(&root, name, model, "q1 0 b 1\n", 0);
        let mut summary: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("summary.json")).unwrap()).unwrap();
        summary["pool_json_sha256"] = "cj".into();
        summary["pool_tsv_sha256"] = "ct".into();
        summary["like"] = serde_json::json!({"pool_json_sha256": "pj", "pool_tsv_sha256": "pt"});
        summary["queries"] = serde_json::json!([{"qid": "q1", "prompt": "c1"}]);
        fs::write(dir.join("summary.json"), summary.to_string()).unwrap();
        path(dir)
    };
    let merged = path(root.join("merged.qrels"));
    let median = |c: &str| {
        eval(&[
            "median", "--judged", &a, "--judged", &b, "--judged", c, "--out", &merged,
        ])
    };
    // C 가 A 나 B 와 같은 모델이면 멈추고 합친 판정을 쓰지 않는다.
    for (model, roles) in [("opus", "A·C"), ("haiku", "B·C")] {
        let stopped = median(&third(&format!("c-{model}"), model));
        assert!(!stopped.status.success());
        let error = text(&stopped.stderr);
        assert!(
            error.contains(&format!("{roles} 가 같은 판정자의 판정이다")),
            "{error}"
        );
        assert!(
            error.contains(&format!("모델이 같다(claude-{model})")),
            "{error}"
        );
        assert!(!Path::new(&merged).exists());
    }
    // 다른 모델이면 합친다: (q1, b) 는 0·1·1 의 중앙값 1.
    let ok = median(&third("c-fable", "fable"));
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    assert_eq!(fs::read_to_string(&merged).unwrap(), "q1 0 a 2\nq1 0 b 1\n");
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn one_sided_pending_is_named_before_packets() {
    let root = std::env::temp_dir().join(format!("hapax-eval-pending-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let path = |p: PathBuf| p.to_str().unwrap().to_owned();
    // PR #12 리뷰(Opus): A 는 q1 만 판정했고(q2 덜 판정), B 는 q1·q2 를 다 판정했다.
    let a = path(folder(&root, "a", "opus", "q1 0 a 2\n", 1));
    let b = folder(&root, "b", "haiku", "q1 0 a 1\nq2 0 c 0\n", 0);
    let mut summary: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(b.join("summary.json")).unwrap()).unwrap();
    summary["queries"] =
        serde_json::json!([{"qid": "q1", "prompt": "p1"}, {"qid": "q2", "prompt": "p2"}]);
    fs::write(b.join("summary.json"), summary.to_string()).unwrap();
    let b = path(b);
    for (command, out) in [("disagree", "split.tsv"), ("median", "merged.qrels")] {
        let out = path(root.join(out));
        // 묶음이 다르다가 아니라 덜 판정했다고 멈추고 처방을 말한다.
        let stopped = eval(&[command, "--judged", &a, "--judged", &b, "--out", &out]);
        assert!(!stopped.status.success());
        let error = text(&stopped.stderr);
        assert!(
            error.contains("덜 판정한 질의가 있다(pending: A 1 · B 0)"),
            "{error}"
        );
        assert!(error.contains("마저 판정하라"), "{error}");
        assert!(!error.contains("판정 조건이 다르다"), "{error}");
        assert!(
            !error.contains("그 전에"),
            "묶음·조건이 같으면 덧붙이지 않는다: {error}"
        );
        // --allow-pending 이어도 쌍이 어긋나면 멈춘다. 그때도 pending 과 처방을 말하고, 진행한다고 쓰지 않는다.
        let args = [
            "--judged",
            &a,
            "--judged",
            &b,
            "--allow-pending",
            "--out",
            &out,
        ];
        let allowed = eval(&[&[command][..], &args].concat());
        assert!(!allowed.status.success());
        let error = text(&allowed.stderr);
        assert!(error.contains("한쪽에만 있는 질의 1개(예: q2)"), "{error}");
        assert!(
            error.contains("pending: A 1 · B 0") && error.contains("마저 판정하라"),
            "{error}"
        );
        assert!(!text(&allowed.stdout).contains("진행한다"));
        assert!(!Path::new(&out).exists(), "멈추면 쓰지 않는다");
    }

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn bare_qrels_are_compared_by_bytes() {
    let root = std::env::temp_dir().join(format!("hapax-eval-bare-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let path = |p: PathBuf| p.to_str().unwrap().to_owned();
    // PR #12 리뷰(Sonnet): --qrels 는 조건이 없어도 두 파일이 바이트까지 같으면 멈춘다(모델 칸만 건너뛴다).
    let file = |name: &str, body: &str| {
        let at = root.join(name);
        fs::write(&at, body).unwrap();
        path(at)
    };
    let x = file("x.qrels", "q1 0 a 2\nq1 0 b 0\n");
    let copy = file("copy.qrels", "q1 0 a 2\nq1 0 b 0\n");
    let y = file("y.qrels", "q1 0 a 2\nq1 0 b 1\n");
    for (command, out) in [("disagree", "split.tsv"), ("median", "merged.qrels")] {
        let out = path(root.join(out));
        for second in [&x, &copy] {
            let same = eval(&[command, "--qrels", &x, "--qrels", second, "--out", &out]);
            assert!(!same.status.success());
            let error = text(&same.stderr);
            assert!(error.contains("A·B 가 같은 판정자의 판정이다"), "{error}");
            assert!(
                error.contains("바이트까지 같다") && !error.contains("모델"),
                "{error}"
            );
            assert!(!Path::new(&out).exists());
        }
    }
    let ok = eval(&[
        "disagree",
        "--qrels",
        &x,
        "--qrels",
        &y,
        "--out",
        &path(root.join("split.tsv")),
    ]);
    assert!(ok.status.success(), "{}", text(&ok.stderr));
    assert!(text(&ok.stdout).starts_with("쌍 2 · 갈린 쌍 1"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn pending_stop_also_names_condition_and_packet_differences() {
    let root = std::env::temp_dir().join(format!("hapax-eval-before-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let path = |p: PathBuf| p.to_str().unwrap().to_owned();
    let patch = |dir: &PathBuf, edit: &dyn Fn(&mut serde_json::Value)| {
        let at = dir.join("summary.json");
        let mut summary: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&at).unwrap()).unwrap();
        edit(&mut summary);
        fs::write(&at, summary.to_string()).unwrap();
    };
    // PR #12 재확인(rc) 반례: A 는 다 판정했다. B 는 다른 풀의 폴더를 잘못 고른 꼴이다(묶음 sha·CLI 판이 다르고
    // pending 2). pending 만 말하면 B 의 묶음으로 남은 질의를 판정한 뒤에야 묶음 오류를 만난다.
    let a = path(folder(&root, "a", "opus", "q1 0 a 2\n", 0));
    let b = folder(&root, "b", "haiku", "q1 0 a 1\n", 2);
    patch(&b, &|summary| {
        summary["pool_tsv_sha256"] = "other".into();
        summary["cli_versions"] = serde_json::json!(["1.1"]);
    });
    let b = path(b);
    for (command, out) in [("disagree", "split.tsv"), ("median", "merged.qrels")] {
        let out = path(root.join(out));
        let stopped = eval(&[command, "--judged", &a, "--judged", &b, "--out", &out]);
        assert!(!stopped.status.success());
        let error = text(&stopped.stderr);
        assert!(
            error.contains("pending: A 0 · B 2") && error.contains("마저 판정하라"),
            "{error}"
        );
        assert!(
            error.contains(
                "그 전에: A·B 의 판정 조건이 다르다 — CLI 판: A 1.0 · B 1.1 / 묶음(pool.json·pool.tsv sha256)이 다르다"
            ),
            "{error}"
        );
        assert!(!Path::new(&out).exists());
    }
    // 셋째 판정도: A·B 는 맞고 C 가 덜 판정했으며 CLI 판이 다르고 like 기록이 없다.
    let fine = path(folder(&root, "fine", "haiku", "q1 0 a 1\n", 0));
    let c = folder(&root, "c", "fable", "q1 0 a 0\n", 1);
    patch(&c, &|summary| {
        summary["pool_json_sha256"] = "cj".into();
        summary["cli_versions"] = serde_json::json!(["1.1"]);
    });
    let c = path(c);
    let merged = path(root.join("merged.qrels"));
    let args = [
        "median", "--judged", &a, "--judged", &fine, "--judged", &c, "--out", &merged,
    ];
    let stopped = eval(&args);
    assert!(!stopped.status.success());
    let error = text(&stopped.stderr);
    assert!(error.contains("pending: A 0 · B 0 · C 1"), "{error}");
    assert!(error.contains("그 전에: 셋째 판정의 조건이 A 와 맞지 않는다 — CLI 판: A 1.0 · C 1.1 / 셋째 묶음에 like 기록이 없다"), "{error}");
    assert!(!error.contains("A·B 의 판정 조건이 다르다"), "{error}");
    assert!(!Path::new(&merged).exists());
    fs::remove_dir_all(&root).unwrap();
}

/// 나뉜 판정(묶음 나누기 한도 > 0)과 안 나뉜 판정은 합치지 않는다. 한도가 같으면 나뉜 폴더 둘도 받는다.
#[test]
fn split_and_unsplit_judgments_do_not_mix() {
    let root = std::env::temp_dir().join(format!("hapax-eval-split-cli-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let with_limit = |dir: &Path, limit: usize| {
        let path = dir.join("summary.json");
        let mut summary: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        summary["max_packet_chars"] = limit.into();
        fs::write(&path, summary.to_string()).unwrap();
    };
    let a = folder(&root, "a", "opus", "q1 0 a 2\nq1 0 b 0\n", 0);
    let b = folder(&root, "b", "haiku", "q1 0 a 2\nq1 0 b 1\n", 0);
    with_limit(&a, 150_000);
    let path = |p: &PathBuf| p.to_str().unwrap().to_owned();
    let out = path(&root.join("split.tsv"));
    let mixed = eval(&[
        "disagree",
        "--judged",
        &path(&a),
        "--judged",
        &path(&b),
        "--out",
        &out,
    ]);
    assert!(!mixed.status.success());
    assert!(
        text(&mixed.stderr).contains("묶음 나누기 한도(max_packet_chars): A 150000 · B 0"),
        "{}",
        text(&mixed.stderr)
    );
    with_limit(&b, 150_000);
    let both = eval(&[
        "disagree",
        "--judged",
        &path(&a),
        "--judged",
        &path(&b),
        "--out",
        &out,
    ]);
    assert!(both.status.success(), "{}", text(&both.stderr));
    assert!(text(&both.stdout).starts_with("쌍 2 · 갈린 쌍 1"));
    fs::remove_dir_all(&root).unwrap();
}
