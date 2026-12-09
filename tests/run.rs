//! M4: kojo new / run / status の統合テスト。偽のエージェントだけを使う(§9.1)。

mod common;

use common::Sandbox;
use common::repo::{Repo, text};
use std::fs;
use std::path::PathBuf;

#[test]
fn new_creates_task_worktree_and_copies() {
    let r = Repo::new("run_new", 2, false);
    r.new_task("0001");
    let t = r.task("0001");
    // 工程と雛形のコピー
    assert_eq!(
        fs::read_to_string(t.join("protocol.toml")).unwrap(),
        fs::read_to_string(r.root.join(".kojo/protocols/t.toml")).unwrap()
    );
    assert_eq!(
        fs::read_to_string(t.join("protocol-files/prompts/a.md")).unwrap(),
        "goal: {{goal}}\n"
    );
    assert!(t.join("protocol-files/prompts/b.md").is_file());
    // 状態
    let st = r.state("0001");
    assert_eq!(st["task_id"], "0001");
    assert_eq!(st["goal"], "足し算");
    assert_eq!(st["protocol_version"], "0.1");
    assert_eq!(st["protocol_hash"].as_str().unwrap().len(), 40);
    for i in 0..3 {
        assert_eq!(r.stage_state("0001", i)["state"], "pending");
    }
    // worktree はリポジトリの外(HOME の下)にある
    let wt = PathBuf::from(st["worktree"].as_str().unwrap());
    assert!(
        wt.starts_with(r.sb.home.join(".local/share/kojo/worktrees")),
        "{wt:?}"
    );
    assert!(!wt.starts_with(&r.root));
    assert!(wt.join("README").is_file());
    let br = r.sb.git(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(text(&br.stdout).trim(), "kojo/0001");
    // 元のリポジトリからは何も見えない
    let s =
        r.sb.git(&r.root, &["status", "--porcelain", "--untracked-files=all"]);
    assert_eq!(text(&s.stdout), "");
}

#[test]
fn new_rejects_invalid_requests_and_creates_nothing() {
    let r = Repo::new("run_new_bad", 2, false);
    let wt_base = r.sb.home.join(".local/share/kojo/worktrees");
    let cases: Vec<(&[&str], &str)> = vec![
        (
            &["new", "../x", "--goal", "g", "--protocol", "t"],
            "task-id",
        ),
        (
            &["new", "x", "--goal", "g", "--protocol", "nope"],
            "見つかりません",
        ),
        (&["new", "x", "--goal", "g", "--protocol", "../t"], "工程名"),
    ];
    for (args, frag) in cases {
        let out = r.kojo(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(
            text(&out.stderr).contains(frag),
            "{args:?}: {}",
            text(&out.stderr)
        );
    }
    // project.toml に無いゲート
    fs::write(
        r.root.join(".kojo/project.toml"),
        "[gates]\nbuild = [\"true\"]\n",
    )
    .unwrap();
    let out = r.kojo(&["new", "x", "--goal", "g", "--protocol", "t"]);
    assert!(
        text(&out.stderr).contains("\"test\""),
        "{}",
        text(&out.stderr)
    );
    fs::write(
        r.root.join(".kojo/project.toml"),
        "[gates]\nbuild = [\"true\"]\ntest = [\"true\"]\n",
    )
    .unwrap();
    // 雛形の知らない置き換え
    let pa = r.root.join(".kojo/protocols/prompts/a.md");
    fs::write(&pa, "{{goals}}").unwrap();
    let out = r.kojo(&["new", "x", "--goal", "g", "--protocol", "t"]);
    assert!(text(&out.stderr).contains("goals"), "{}", text(&out.stderr));
    // 雛形が無い
    fs::rename(&pa, r.sb.dir.join("a.md.moved")).unwrap();
    let out = r.kojo(&["new", "x", "--goal", "g", "--protocol", "t"]);
    assert!(text(&out.stderr).contains("a.md"), "{}", text(&out.stderr));

    assert!(!r.task("x").exists());
    assert!(!wt_base.exists(), "検証に失敗したのに worktree ができた");
}

#[test]
fn new_duplicate_task_and_uninitialized_repo() {
    let r = Repo::new("run_dup", 2, false);
    r.new_task("0001");
    let out = r.kojo(&["new", "0001", "--goal", "g", "--protocol", "t"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("既に"));

    let other = r.sb.git_repo("plain");
    let out = r.sb.kojo(&other, &["new", "x", "--goal", "g"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("kojo init"),
        "{}",
        text(&out.stderr)
    );
}

#[test]
fn new_requires_a_commit() {
    let sb = Sandbox::new("run_nocommit");
    let root = sb.git_repo("repo");
    assert!(sb.kojo(&root, &["init"]).status.success());
    fs::write(
        root.join(".kojo/project.toml"),
        "[gates]\nbuild = [\"true\"]\ntest = [\"true\"]\n",
    )
    .unwrap();
    let out = sb.kojo(&root, &["new", "x", "--goal", "g"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("コミット"),
        "{}",
        text(&out.stderr)
    );
    assert!(!root.join(".kojo/tasks/x").exists());
}

#[test]
fn run_all_stages_then_rerun_does_nothing() {
    let r = Repo::new("run_all", 2, false);
    r.new_task("0001");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("完了"));
    for (i, s) in ["a", "b", "c"].iter().enumerate() {
        assert_eq!(r.count(s), 1, "{s}");
        assert_eq!(r.stage_state("0001", i)["state"], "done");
    }
    assert_eq!(
        fs::read_to_string(r.task("0001").join("handoffs/b/B.md")).unwrap(),
        "impl\n"
    );

    // もう一度 run しても、合格済みの段階はやり直さない
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(0));
    for s in ["a", "b", "c"] {
        assert_eq!(r.count(s), 1, "{s}");
    }
    let out = r.kojo(&["status"]);
    assert!(text(&out.stdout).contains("0001") && text(&out.stdout).contains("完了"));
}

#[test]
fn protocol_change_after_new_has_no_effect() {
    let r = Repo::new("run_copy", 2, false);
    r.new_task("0001");
    // 元の工程を壊しても、タスクはコピーを使う
    fs::write(r.root.join(".kojo/protocols/t.toml"), "broken = ").unwrap();
    fs::write(r.root.join(".kojo/protocols/prompts/a.md"), "{{nope}}").unwrap();
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
}

#[test]
fn resume_after_crash_continues_from_interrupted_stage() {
    let r = Repo::new("run_crash", 3, false);
    r.new_task("0001");
    r.flag("crash-b");
    // 段階 b のエージェントが kojo を KILL する(途中で止まった状態を作る)
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), None, "kojo がシグナルで止まっていない");
    assert_eq!(r.stage_state("0001", 0)["state"], "done");
    assert_eq!(r.stage_state("0001", 1)["state"], "running");
    assert_eq!(r.stage_state("0001", 1)["attempt"], 1);

    r.flag("allow-b");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    // a はやり直さない。b は試行 2 から
    assert_eq!(r.count("a"), 1);
    assert_eq!(
        fs::read_to_string(r.sb.dir.join("count-b")).unwrap(),
        "1\n2\n"
    );
    assert_eq!(r.count("c"), 1);
    let logs = r.task("0001").join("logs/b");
    assert!(logs.join("attempt-1/prompt.md").is_file());
    assert!(logs.join("attempt-2/prompt.md").is_file());
    assert_eq!(r.state("0001")["stages"][1]["attempts_used"], 2);
}

#[test]
fn resume_with_no_attempts_left_escalates() {
    let r = Repo::new("run_crash_exhausted", 1, false);
    r.new_task("0001");
    r.flag("crash-b");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), None);
    r.flag("allow-b");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(11), "{}", text(&out.stdout));
    assert_eq!(r.count("b"), 1, "上限を超えて起動してはいけない");
    assert_eq!(r.stage_state("0001", 1)["state"], "escalated");
}

#[test]
fn escalated_task_stays_stopped() {
    let r = Repo::new("run_escalate", 2, false);
    r.new_task("0001");
    r.flag("fail-b");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(11));
    assert!(text(&out.stdout).contains("エスカレーション"));
    assert_eq!(r.count("b"), 2);
    assert_eq!(r.count("c"), 0);
    let st = r.stage_state("0001", 1);
    assert_eq!(st["state"], "escalated");
    assert!(
        st["reason"].as_str().unwrap().contains("agent")
            || st["reason"].as_str().unwrap().contains("エージェント")
    );

    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(11));
    assert_eq!(
        r.count("b"),
        2,
        "エスカレーション後に勝手にやり直してはいけない"
    );

    let out = r.kojo(&["status", "0001"]);
    let s = text(&out.stdout);
    assert!(s.contains("エスカレーション") && s.contains("理由"), "{s}");
}

#[test]
fn approval_stage_stops_and_waits() {
    let r = Repo::new("run_approval", 2, true);
    r.new_task("0001");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(10), "{}", text(&out.stderr));
    assert_eq!(r.stage_state("0001", 0)["state"], "awaiting_approval");
    assert_eq!(r.count("b"), 0);
    // 承認が無い限り進まない
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(10));
    assert_eq!(r.count("a"), 1);
    assert_eq!(r.count("b"), 0);
    let s = text(&r.kojo(&["status", "0001"]).stdout);
    assert!(
        s.contains("承認待ち") && s.contains("kojo approve 0001 a"),
        "{s}"
    );
}

#[test]
fn status_reports_missing_evidence() {
    let r = Repo::new("run_evidence", 2, false);
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    // handoff の成果物が無くなったら「足りない証拠」として出す
    let b = r.task("0001").join("handoffs/b/B.md");
    fs::rename(&b, r.sb.dir.join("B.md.moved")).unwrap();
    let s = text(&r.kojo(&["status", "0001"]).stdout);
    assert!(s.contains("足りない証拠: B.md"), "{s}");
}

#[test]
fn tampered_state_is_rejected() {
    let r = Repo::new("run_tamper", 2, false);
    r.new_task("0001");
    let p = r.task("0001").join("state.json");
    let mut v = r.state("0001");
    v["stages"][0]["state"] = serde_json::json!({"state": "done"});
    v["stages"][1]["id"] = "zzz".into();
    fs::write(&p, v.to_string()).unwrap();
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("一致しません"),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(r.count("a") + r.count("b"), 0);
}

#[test]
fn run_unknown_task() {
    let r = Repo::new("run_unknown", 2, false);
    let out = r.kojo(&["run", "nope"]);
    assert_eq!(out.status.code(), Some(1));
    let out = r.kojo(&["status", "nope"]);
    assert_eq!(out.status.code(), Some(1));
    let out = r.kojo(&["status"]);
    assert!(text(&out.stdout).contains("タスクはありません"));
}

#[test]
fn swapped_git_link_is_not_followed_and_escalates() {
    let r = Repo::new("run_fake_gitdir", 2, false);
    r.new_task("0001");
    r.flag("fakegit-b");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(11), "{}", text(&out.stdout));
    // kojo の git は偽のリポジトリを読まない(fsmonitor のコマンドが動かない)
    assert!(
        !r.sb.dir.join("FSMONITOR_RAN").exists(),
        "偽の .git の設定のコマンドが実行された"
    );
    // やり直さずに止める
    assert_eq!(r.count("b"), 1);
    let st = r.stage_state("0001", 1);
    assert_eq!(st["state"], "escalated");
    assert!(st["reason"].as_str().unwrap().contains(".git"), "{st}");
    // status は git_dir を出さない(nvim などが git を実行しないように)
    let out = r.kojo(&["status", "--json", "0001"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["git_dir"].is_null(), "{}", v["git_dir"]);
    assert!(!r.sb.dir.join("FSMONITOR_RAN").exists());
    // 対照: 修正前の呼び方(git -C <worktree>)なら、偽の設定のコマンドが動くこと(テストの仕掛けが効いている)
    let wt = PathBuf::from(r.state("0001")["worktree"].as_str().unwrap());
    r.sb.command("git", &wt)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(
        r.sb.dir.join("FSMONITOR_RAN").exists(),
        "仕掛けが効いていない"
    );
}

#[test]
fn status_reports_git_dir_of_untouched_worktree() {
    let r = Repo::new("run_git_dir", 2, false);
    r.new_task("0001");
    let out = r.kojo(&["status", "--json", "0001"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let gd = PathBuf::from(v["git_dir"].as_str().expect("git_dir"));
    assert!(gd.join("HEAD").is_file(), "{gd:?}");
    assert!(gd.starts_with(r.root.join(".git/worktrees")), "{gd:?}");
}
