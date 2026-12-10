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

/// 完了したら、取り込む手順(git merge)を表示する。kojo 自身はマージしない。表示どおりに実行すれば入る。
#[test]
fn done_task_shows_merge_commands_that_work() {
    let r = Repo::new("run_merge_hint", 2, false);
    r.new_task("m1");
    let out = r.kojo(&["run", "m1"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    let o = text(&out.stdout);
    assert!(o.contains("git log --oneline HEAD..kojo/m1"), "{o}");
    assert!(o.contains("git merge kojo/m1"), "{o}");
    assert!(!r.root.join("B.md").exists(), "kojo がマージした");
    let detail = text(&r.kojo(&["status", "m1"]).stdout);
    assert!(detail.contains("git merge kojo/m1"), "{detail}");

    let m = r.sb.git(&r.root, &["merge", "-q", "--no-edit", "kojo/m1"]);
    assert!(m.status.success(), "{}", text(&m.stderr));
    assert_eq!(fs::read_to_string(r.root.join("B.md")).unwrap(), "impl\n");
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

/// --protocol を省くと組み込みの sbx。kojo new でサンドボックスを作る(偽の sbx で確かめる)。
#[test]
fn default_protocol_is_sbx_and_creates_sandbox() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new("run_default_sbx", 2, false);
    let log = r.sb.dir.join("sbx-log");
    let fake = r.sb.bin.join("sbx");
    let script = |code: i32| {
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\necho 'sbx: something wrong' >&2\nexit {code}\n",
            log.display()
        )
    };
    fs::write(&fake, script(0)).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let out = r.kojo(&["new", "s1", "--goal", "g"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(r.state("s1")["protocol_name"], "sbx");
    let wt = r.state("s1")["worktree"].as_str().unwrap().to_string();
    let created = fs::read_to_string(&log).unwrap();
    let name = created
        .strip_prefix("--no-input create --name ")
        .and_then(|r| r.split(' ').next())
        .unwrap()
        .to_string();
    assert!(
        name.starts_with("kojo-s1-") && name.len() == 16,
        "{created}"
    );
    assert_eq!(
        created,
        format!("--no-input create --name {name} --static-mcp none --skills off claude {wt}\n")
    );
    assert!(text(&out.stdout).contains("setup_cmd: 成功"));

    // sbx が失敗したら、basic を使う道を案内する
    fs::write(&fake, script(3)).unwrap();
    let out = r.kojo(&["new", "s2", "--goal", "g"]);
    assert_eq!(out.status.code(), Some(1));
    let e = text(&out.stderr);
    assert!(
        e.contains("--protocol basic") && e.contains("sbx secret set anthropic"),
        "{e}"
    );

    // 準備に失敗したタスクは、kojo run しても AI を動かさずに止まる
    fs::write(&fake, script(0)).unwrap();
    fs::write(&log, "").unwrap();
    let out = r.kojo(&["run", "s2"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("準備"), "{}", text(&out.stderr));
    assert_eq!(fs::read_to_string(&log).unwrap(), "", "sbx exec を呼んだ");
    // 片付けの一覧に出る。サンドボックスはこのタスクのものとは限らないので、sbx rm は出さない
    let out = r.kojo(&["status"]);
    let o = text(&out.stdout);
    assert!(o.contains("準備(setup_cmd)が成功していません"), "{o}");
    let s2 = o
        .lines()
        .skip_while(|l| !l.contains("/s2"))
        .take(3)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !s2.contains("sbx rm") && s2.contains("worktree remove"),
        "{s2}"
    );
    r.sb.assert_no_ai_called();
}

/// 別のプロジェクトで同じタスク id を使っても、サンドボックスの名前はぶつからない。
#[test]
fn same_task_id_in_two_projects_gets_different_sandboxes() {
    use std::os::unix::fs::PermissionsExt;
    let a = Repo::new("run_sbx_a", 2, false);
    let b = Repo::new("run_sbx_b", 2, false);
    let mut names = Vec::new();
    for r in [&a, &b] {
        let log = r.sb.dir.join("sbx-log");
        let fake = r.sb.bin.join("sbx");
        fs::write(
            &fake,
            format!("#!/bin/sh\necho \"$*\" >> '{}'\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let out = r.kojo(&["new", "task-1", "--goal", "g"]);
        assert!(out.status.success(), "{}", text(&out.stderr));
        let created = fs::read_to_string(&log).unwrap();
        names.push(created.split(' ').nth(3).unwrap().to_string());
    }
    assert!(names[0].starts_with("kojo-task-1-"), "{names:?}");
    assert_ne!(names[0], names[1]);
}

/// gate_prefix があれば、AI を動かす前に隔離(docker)が使えるかを試す。使えなければ止めて案内する。
#[test]
fn run_checks_gate_prefix_before_ai() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new("run_gate_check", 2, false);
    fs::write(
        r.root.join(".kojo/project.toml"),
        "gate_prefix = [\"docker\", \"run\", \"img:1\"]\n\
         [gates]\nbuild = [\"true\"]\ntest = [\"/bin/sh\", \"-c\", \"test -f B.md\"]\n",
    )
    .unwrap();
    let log = r.sb.dir.join("docker-log");
    let fake = r.sb.bin.join("docker");
    // 偽の docker: 引数を記録し、"run img:1" を捨てて、残り(ゲートのコマンド)を実行する
    let script = |code: i32| {
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nif [ {code} -ne 0 ]; then echo 'Unable to find image' >&2; exit {code}; fi\nshift 2\nexec \"$@\"\n",
            log.display()
        )
    };
    fs::write(&fake, script(125)).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    r.new_task("g1");

    let out = r.kojo(&["run", "g1"]);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out.stdout));
    let e = text(&out.stderr);
    assert!(
        e.contains("docker pull img:1") && e.contains("Unable to find image"),
        "{e}"
    );
    assert!(e.contains("gate_prefix = []"), "{e}");
    assert_eq!(r.count("a"), 0, "隔離が使えないのに AI を動かした");
    assert_eq!(fs::read_to_string(&log).unwrap(), "run img:1 true\n");

    // 使えるようになれば、そのまま進む
    fs::write(&fake, script(0)).unwrap();
    let out = r.kojo(&["run", "g1"]);
    assert!(r.count("a") >= 1, "{}", text(&out.stderr));
}
