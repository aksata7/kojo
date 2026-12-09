//! M5: kojo approve / reject と、承認なしでは進まないことのテスト(§9)。

mod common;

use common::repo::{Repo, text};
use std::fs;

/// 段階 a(承認が必要)で止まったタスク。
fn awaiting(name: &str) -> Repo {
    let r = Repo::new(name, 2, true);
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    assert_eq!(r.stage_state("0001", 0)["state"], "awaiting_approval");
    r
}

fn approval_file(r: &Repo, stage: &str) -> std::path::PathBuf {
    r.task("0001")
        .join("approvals")
        .join(format!("{stage}.json"))
}

/// 正しい承認ファイルの中身(テストで1か所ずつ壊すため)。
fn valid_approval(r: &Repo) -> serde_json::Value {
    let hash = r.sb.git(
        &r.root,
        &[
            "hash-object",
            &r.task("0001").join("handoffs/a/A.md").to_string_lossy(),
        ],
    );
    serde_json::json!({
        "task": "0001",
        "stage": "a",
        "decision": "approve",
        "by": "alice",
        "ts_ms": 1,
        "attempt": 1,
        "outputs": {"A.md": text(&hash.stdout).trim()},
    })
}

#[test]
fn approve_then_run_continues() {
    let r = awaiting("ap_ok");
    let out = r.kojo(&["approve", "0001", "a", "--by", "alice"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(r.stage_state("0001", 0)["state"], "approved");
    assert_eq!(r.stage_state("0001", 0)["by"], "alice");
    // 承認ファイルが残る(試行番号と成果物のハッシュつき)
    let f: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(approval_file(&r, "a")).unwrap()).unwrap();
    assert_eq!(f, {
        let mut v = valid_approval(&r);
        v["ts_ms"] = f["ts_ms"].clone();
        v
    });
    // 承認しただけでは進まない(AI は起動しない)
    assert_eq!(r.count("b"), 0);
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(r.stage_state("0001", 0)["state"], "done");
    assert_eq!((r.count("a"), r.count("b"), r.count("c")), (1, 1, 1));
}

#[test]
fn approve_by_defaults_to_user() {
    let r = awaiting("ap_user");
    let out =
        r.sb.command(env!("CARGO_BIN_EXE_kojo"), &r.root)
            .env("USER", "carol")
            .args(["approve", "0001", "a"])
            .output()
            .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(r.stage_state("0001", 0)["by"], "carol");
}

#[test]
fn approve_without_any_name_fails() {
    let r = awaiting("ap_noname");
    // Sandbox の環境には USER も LOGNAME も無い
    let out = r.kojo(&["approve", "0001", "a"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("--by"));
    assert!(!approval_file(&r, "a").exists());
}

#[test]
fn no_approval_file_does_not_proceed() {
    let r = awaiting("ap_none");
    for _ in 0..2 {
        assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    }
    assert_eq!((r.count("a"), r.count("b")), (1, 0));
}

#[test]
fn approval_of_other_stage_only_does_not_proceed() {
    let r = awaiting("ap_other");
    // 別の段階の承認ファイルしかない
    let mut v = valid_approval(&r);
    v["stage"] = "b".into();
    fs::create_dir_all(r.task("0001").join("approvals")).unwrap();
    fs::write(approval_file(&r, "b"), v.to_string()).unwrap();
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    assert_eq!(r.count("b"), 0);
    assert_eq!(r.stage_state("0001", 0)["state"], "awaiting_approval");
}

type Edit = Box<dyn Fn(&mut serde_json::Value)>;

#[test]
fn invalid_approval_files_stop_with_error() {
    let cases: Vec<(&str, Edit)> = vec![
        ("other task", Box::new(|v| v["task"] = "0002".into())),
        ("stage mismatch", Box::new(|v| v["stage"] = "b".into())),
        ("APPROVE", Box::new(|v| v["decision"] = "APPROVE".into())),
        ("space", Box::new(|v| v["decision"] = " approve".into())),
        ("approved", Box::new(|v| v["decision"] = "approved".into())),
        ("bool", Box::new(|v| v["decision"] = true.into())),
        ("empty by", Box::new(|v| v["by"] = " ".into())),
        ("old attempt", Box::new(|v| v["attempt"] = 0.into())),
        (
            "hash",
            Box::new(|v| v["outputs"]["A.md"] = "0".repeat(40).into()),
        ),
        (
            "missing output",
            Box::new(|v| v["outputs"] = serde_json::json!({})),
        ),
        (
            "extra output",
            Box::new(|v| v["outputs"]["X.md"] = "0".into()),
        ),
        ("unknown field", Box::new(|v| v["approved"] = true.into())),
        (
            "approve with reason",
            Box::new(|v| v["reason"] = "ok".into()),
        ),
        (
            "reject without reason",
            Box::new(|v| v["decision"] = "reject".into()),
        ),
        (
            "missing by",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("by");
            }),
        ),
    ];
    for (i, (name, edit)) in cases.into_iter().enumerate() {
        let r = awaiting(&format!("ap_bad{i}"));
        let mut v = valid_approval(&r);
        edit(&mut v);
        fs::create_dir_all(r.task("0001").join("approvals")).unwrap();
        fs::write(approval_file(&r, "a"), v.to_string()).unwrap();
        let out = r.kojo(&["run", "0001"]);
        assert_eq!(out.status.code(), Some(1), "{name}: {}", text(&out.stdout));
        assert!(
            text(&out.stderr).contains("承認ファイル"),
            "{name}: {}",
            text(&out.stderr)
        );
        assert_eq!(r.count("b"), 0, "{name}");
        assert_eq!(
            r.stage_state("0001", 0)["state"],
            "awaiting_approval",
            "{name}"
        );
    }
}

#[test]
fn broken_approval_json_stops() {
    for (i, body) in [
        "",
        "{",
        "null",
        "[]",
        "approve",
        "{\"decision\":\"approve\"}",
    ]
    .into_iter()
    .enumerate()
    {
        let r = awaiting(&format!("ap_json{i}"));
        fs::create_dir_all(r.task("0001").join("approvals")).unwrap();
        fs::write(approval_file(&r, "a"), body).unwrap();
        assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(1), "{body:?}");
        assert_eq!(r.count("b"), 0);
    }
}

#[test]
fn handwritten_valid_approval_is_accepted() {
    // 承認ファイルを読む関数だけが状態を進める(kojo approve を使わなくても、正しい内容なら通る)
    let r = awaiting("ap_hand");
    fs::create_dir_all(r.task("0001").join("approvals")).unwrap();
    fs::write(
        approval_file(&r, "a"),
        valid_approval(&r).to_string().replace(',', ",\r\n"),
    )
    .unwrap();
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
}

#[test]
fn handoff_changed_after_approval_is_refused() {
    let r = awaiting("ap_changed");
    // kojo approve と run の間に成果物が変わった、という状況を作る:
    // approve の前に承認ファイルを書き、そのあと handoff を書き換える
    fs::create_dir_all(r.task("0001").join("approvals")).unwrap();
    fs::write(approval_file(&r, "a"), valid_approval(&r).to_string()).unwrap();
    fs::write(r.task("0001").join("handoffs/a/A.md"), "changed\n").unwrap();
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("成果物が変わって"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(r.count("b"), 0);
}

#[test]
fn approve_errors() {
    let r = awaiting("ap_errors");
    // 承認待ちでない段階・存在しない段階・存在しないタスク
    for (args, frag) in [
        (
            &["approve", "0001", "b", "--by", "a"][..],
            "承認待ちではありません",
        ),
        (&["approve", "0001", "zzz", "--by", "a"][..], "ありません"),
        (&["approve", "9999", "a", "--by", "a"][..], "ありません"),
        (
            &["reject", "0001", "b", "--reason", "x", "--by", "a"][..],
            "承認待ちではありません",
        ),
    ] {
        let out = r.kojo(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            text(&out.stderr).contains(frag),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    assert!(!approval_file(&r, "b").exists());
    // 2回承認はできない
    assert!(
        r.kojo(&["approve", "0001", "a", "--by", "a"])
            .status
            .success()
    );
    let out = r.kojo(&["approve", "0001", "a", "--by", "b"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(r.stage_state("0001", 0)["by"], "a");
}

#[test]
fn reject_is_terminal() {
    let r = awaiting("ap_reject");
    let out = r.kojo(&[
        "reject",
        "0001",
        "a",
        "--reason",
        "仕様が足りない",
        "--by",
        "bob",
    ]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let st = r.stage_state("0001", 0);
    assert_eq!(st["state"], "rejected");
    assert_eq!(st["by"], "bob");
    assert_eq!(st["reason"], "仕様が足りない");
    let f: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(approval_file(&r, "a")).unwrap()).unwrap();
    assert_eq!(f["decision"], "reject");
    assert_eq!(f["reason"], "仕様が足りない");

    for _ in 0..2 {
        let out = r.kojo(&["run", "0001"]);
        assert_eq!(out.status.code(), Some(11));
        assert!(text(&out.stdout).contains("却下"));
    }
    assert_eq!((r.count("a"), r.count("b")), (1, 0));
    // 却下のあとで承認はできない
    assert_eq!(
        r.kojo(&["approve", "0001", "a", "--by", "x"]).status.code(),
        Some(1)
    );
    let s = text(&r.kojo(&["status", "0001"]).stdout);
    assert!(s.contains("却下") && s.contains("仕様が足りない"), "{s}");
}

#[test]
fn accept_stage_without_outputs() {
    let r = Repo::with("ap_accept", 2, false, true);
    r.new_task("0001");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(10), "{}", text(&out.stderr));
    assert_eq!(r.stage_state("0001", 3)["state"], "awaiting_approval");
    let s = text(&r.kojo(&["status", "0001"]).stdout);
    assert!(s.contains("kojo approve 0001 accept"), "{s}");
    assert!(
        r.kojo(&["approve", "0001", "accept", "--by", "a"])
            .status
            .success()
    );
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    assert_eq!(r.stage_state("0001", 3)["state"], "done");
    assert_eq!((r.count("a"), r.count("b"), r.count("c")), (1, 1, 1));
}
