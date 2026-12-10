//! M6: 段階ごとのコミット、記録帳(ledger.jsonl)、kojo log、writable、不要な worktree。

mod common;

use common::repo::{Repo, text};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

fn ledger(r: &Repo, id: &str) -> Vec<Value> {
    fs::read_to_string(r.task(id).join("ledger.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{l}: {e}")))
        .collect()
}

fn events<'a>(l: &'a [Value], stage: Option<&str>) -> Vec<&'a str> {
    l.iter()
        .filter(|e| stage.is_none() || e["stage"].as_str() == stage)
        .map(|e| e["event"].as_str().unwrap())
        .collect()
}

fn worktree(r: &Repo, id: &str) -> PathBuf {
    PathBuf::from(r.state(id)["worktree"].as_str().unwrap())
}

#[test]
fn full_run_is_recorded() {
    let r = Repo::new("lg_full", 2, false);
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    let l = ledger(&r, "0001");

    let created = &l[0];
    assert_eq!(created["event"], "task_created");
    assert_eq!(created["task"], "0001");
    assert_eq!(created["protocol"], "t");
    assert_eq!(created["protocol_version"], "0.1");
    assert_eq!(created["protocol_hash"], r.state("0001")["protocol_hash"]);
    assert!(
        created["protocol_source"]
            .as_str()
            .unwrap()
            .ends_with("t.toml")
    );

    assert_eq!(
        events(&l, Some("b")),
        [
            "stage_started",
            "attempt_started",
            "agent_run",
            "gate_result",
            "gate_result",
            "stage_passed"
        ]
    );
    for e in &l {
        assert!(e["ts_ms"].as_u64().unwrap() > 1_700_000_000_000);
        assert_eq!(e["task"], "0001");
    }
    let agent = l
        .iter()
        .find(|e| e["event"] == "agent_run" && e["stage"] == "b")
        .unwrap();
    assert_eq!(agent["exit_code"], 0);
    assert_eq!(agent["attempt"], 1);
    assert!(agent["cmd"][0].as_str().unwrap().ends_with("agent.sh"));
    assert!(agent["duration_ms"].is_u64());
    assert!(PathBuf::from(agent["stdout"].as_str().unwrap()).is_file());
    let names: Vec<&str> = agent["env_names"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(names.contains(&"PATH") && names.contains(&"HOME"));
    assert!(agent.get("usage").is_none(), "取れないときは記録しない");

    let gates: Vec<&Value> = l.iter().filter(|e| e["event"] == "gate_result").collect();
    assert_eq!(gates[0]["gate"], "build");
    assert_eq!(gates[1]["gate"], "test");
    assert_eq!(gates[1]["exit_code"], 0);
    assert_eq!(gates[1]["passed"], true);
}

#[test]
fn env_values_are_not_recorded() {
    let r = Repo::new("lg_env", 2, false);
    r.new_task("0001");
    let out =
        r.sb.command(env!("CARGO_BIN_EXE_kojo"), &r.root)
            .env("KOJO_TEST_SECRET", "s3cr3t-value-xyz")
            .env("LANG", "C.UTF-8")
            .args(["run", "0001"])
            .output()
            .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let raw = fs::read_to_string(r.task("0001").join("ledger.jsonl")).unwrap();
    assert!(!raw.contains("s3cr3t-value-xyz"));
    assert!(
        !raw.contains("KOJO_TEST_SECRET"),
        "渡していない変数の名前も残らない"
    );
    assert!(!raw.contains("C.UTF-8"), "渡した変数の値は残さない");
    assert!(raw.contains("\"LANG\""));
}

#[test]
fn token_usage_is_recorded_when_available() {
    let r = Repo::new("lg_usage", 2, false);
    r.flag("usage-a");
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    let l = ledger(&r, "0001");
    let a = l
        .iter()
        .find(|e| e["event"] == "agent_run" && e["stage"] == "a")
        .unwrap();
    assert_eq!(a["usage"]["usage"]["input_tokens"], 123);
    assert_eq!(a["usage"]["usage"]["output_tokens"], 45);
    assert_eq!(a["usage"]["total_cost_usd"], 0.5);
    assert!(
        !fs::read_to_string(r.task("0001").join("ledger.jsonl"))
            .unwrap()
            .contains("完了しました")
    );
}

#[test]
fn each_stage_is_committed_on_task_branch_only() {
    let r = Repo::new("lg_commit", 2, false);
    let main_head = text(&r.sb.git(&r.root, &["rev-parse", "HEAD"]).stdout);
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    let wt = worktree(&r, "0001");
    let log = text(&r.sb.git(&wt, &["log", "--format=%s|%an"]).stdout);
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines,
        [
            "kojo: 0001 c (試行 1)|kojo",
            "kojo: 0001 b (試行 1)|kojo",
            "kojo: 0001 a (試行 1)|kojo",
            "init|kojo-test"
        ]
    );
    // 記録帳のコミット ID と一致する
    let l = ledger(&r, "0001");
    let passed: Vec<&str> = l
        .iter()
        .filter(|e| e["event"] == "stage_passed")
        .map(|e| e["commit"].as_str().unwrap())
        .collect();
    let head = text(&r.sb.git(&wt, &["rev-parse", "HEAD"]).stdout);
    assert_eq!(passed.last().unwrap(), &head.trim());
    // 作業は worktree の中だけ。元のブランチと作業ツリーは変わらない
    assert_eq!(
        text(&r.sb.git(&r.root, &["rev-parse", "HEAD"]).stdout),
        main_head
    );
    assert!(!r.root.join("A.md").exists());
    let st =
        r.sb.git(&r.root, &["status", "--porcelain", "--untracked-files=all"]);
    assert_eq!(text(&st.stdout), "");
    // worktree の作業ツリーはきれい(全部コミットされた)
    let st =
        r.sb.git(&wt, &["status", "--porcelain", "--untracked-files=all"]);
    assert_eq!(text(&st.stdout), "");
}

#[test]
fn hooks_are_not_run_on_commit() {
    let r = Repo::new("lg_hooks", 2, false);
    let marker = r.sb.dir.join("HOOK_RAN");
    let hook = r.root.join(".git/hooks/pre-commit");
    fs::write(
        &hook,
        format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker.display()),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    assert!(!marker.exists());
}

#[test]
fn ledger_is_append_only_across_runs() {
    let r = Repo::new("lg_append", 2, true);
    r.new_task("0001");
    let p = r.task("0001").join("ledger.jsonl");
    let after_new = fs::read_to_string(&p).unwrap();
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    let after_run1 = fs::read_to_string(&p).unwrap();
    assert!(after_run1.starts_with(&after_new));
    assert!(
        r.kojo(&["approve", "0001", "a", "--by", "alice"])
            .status
            .success()
    );
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    let after_run2 = fs::read_to_string(&p).unwrap();
    assert!(after_run2.starts_with(&after_run1));

    let l = ledger(&r, "0001");
    let a = events(&l, Some("a"));
    assert_eq!(
        a,
        [
            "stage_started",
            "attempt_started",
            "agent_run",
            "stage_passed",
            "awaiting_approval",
            "approved"
        ]
    );
    let ap = l.iter().find(|e| e["event"] == "approved").unwrap();
    assert_eq!(ap["by"], "alice");
    assert_eq!(ap["file_hash"].as_str().unwrap().len(), 40);
}

#[test]
fn failures_and_escalation_are_recorded() {
    let r = Repo::new("lg_fail", 2, false);
    r.flag("fail-b");
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(11));
    let l = ledger(&r, "0001");
    assert_eq!(
        events(&l, Some("b")),
        [
            "stage_started",
            "attempt_started",
            "agent_run",
            "attempt_failed",
            "attempt_started",
            "agent_run",
            "attempt_failed",
            "escalated"
        ]
    );
    let f = l.iter().find(|e| e["event"] == "attempt_failed").unwrap();
    assert_eq!(f["check"], "agent");
    assert!(f["reason"].as_str().unwrap().contains("終了コード 1"));
    let runs: Vec<&Value> = l
        .iter()
        .filter(|e| e["event"] == "agent_run" && e["stage"] == "b")
        .collect();
    assert_eq!(runs[0]["exit_code"], 1);
    assert_eq!(runs[1]["attempt"], 2);
}

#[test]
fn rejection_is_recorded() {
    let r = Repo::new("lg_reject", 2, true);
    r.new_task("0001");
    r.kojo(&["run", "0001"]);
    assert!(
        r.kojo(&["reject", "0001", "a", "--reason", "だめ", "--by", "bob"])
            .status
            .success()
    );
    let l = ledger(&r, "0001");
    let rj = l.last().unwrap();
    assert_eq!(rj["event"], "rejected");
    assert_eq!(rj["by"], "bob");
    assert_eq!(rj["reason"], "だめ");
}

#[test]
fn kojo_log_is_readable() {
    let r = Repo::new("lg_show", 2, false);
    r.new_task("0001");
    r.kojo(&["run", "0001"]);
    // 壊れた行が混ざっても止まらない
    let p = r.task("0001").join("ledger.jsonl");
    let mut raw = fs::read_to_string(&p).unwrap();
    raw.push_str("not json\n");
    fs::write(&p, raw).unwrap();
    let out = r.kojo(&["log", "0001"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let s = text(&out.stdout);
    let lines: Vec<&str> = s.lines().collect();
    assert!(lines[0].contains("task_created"), "{s}");
    assert!(lines[0].starts_with("20"), "{s}");
    assert!(s.contains("gate=test") && s.contains("stage_passed"));
    assert!(lines.last().unwrap().starts_with("(壊れた行"));
    assert_eq!(r.kojo(&["log", "nope"]).status.code(), Some(1));
}

#[test]
fn writable_violation_fails_attempt() {
    let r = Repo::new("lg_writable", 1, false);
    let p = r.root.join(".kojo/project.toml");
    let mut t = fs::read_to_string(&p).unwrap();
    t = format!("writable = [\"src/\"]\n{t}");
    fs::write(&p, t).unwrap();
    r.flag("evil-b");
    r.new_task("0001");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(11), "{}", text(&out.stderr));
    let st = r.stage_state("0001", 1);
    assert!(st["reason"].as_str().unwrap().contains("evil.txt"), "{st}");
    let l = ledger(&r, "0001");
    let f = l.iter().find(|e| e["event"] == "attempt_failed").unwrap();
    assert_eq!(f["check"], "writable");
    // 外を変えたら、ゲートは実行しない
    assert!(!l.iter().any(|e| e["event"] == "gate_result"));
}

#[test]
fn writable_allows_listed_dirs_and_outputs() {
    let r = Repo::new("lg_writable_ok", 1, false);
    let p = r.root.join(".kojo/project.toml");
    let t = fs::read_to_string(&p).unwrap();
    fs::write(&p, format!("writable = [\"src/\"]\n{t}")).unwrap();
    r.flag("src-b");
    r.new_task("0001");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(worktree(&r, "0001").join("src/b.rs").is_file());
}

#[test]
fn status_lists_stale_worktrees_without_deleting() {
    let r = Repo::new("lg_stale", 2, false);
    r.new_task("0001");
    r.new_task("0002");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    let s = text(&r.kojo(&["status"]).stdout);
    let wt1 = worktree(&r, "0001");
    let wt2 = worktree(&r, "0002");
    assert!(s.contains("不要になった worktree"), "{s}");
    assert!(
        s.contains(&format!("{}  (タスクは完了しています)", wt1.display())),
        "{s}"
    );
    assert!(
        s.contains(&format!(
            "git -C {} worktree remove {}",
            r.root.display(),
            wt1.display()
        )),
        "{s}"
    );
    assert!(
        !s.contains(&format!("{}  (", wt2.display())),
        "未完了のものは出さない: {s}"
    );
    assert!(wt1.is_dir(), "自動で消してはいけない");
}

#[test]
fn stop_cmd_after_timeout_is_recorded() {
    let r = Repo::new("lg_stop_cmd", 2, false);
    // 段階 b の試行 1 だけ時間切れにする前置きと、stop_cmd を足す
    let p = r.root.join(".kojo/protocols/t.toml");
    let d = r.sb.dir.display().to_string();
    let proto = fs::read_to_string(&p).unwrap();
    let agent_line = proto.lines().find(|l| l.starts_with("cmd = [")).unwrap();
    let agent = &agent_line["cmd = [".len()..agent_line.len() - 1];
    let new_agent = format!(
        "cmd = [\"/bin/sh\", \"-c\", \"if [ \\\"$KOJO_STAGE\\\" = b ] && [ \\\"$KOJO_ATTEMPT\\\" = 1 ]; then sleep 100; fi; exec \\\"$0\\\"\", {agent}]\n\
         stop_cmd = [\"/bin/sh\", \"-c\", \"echo \\\"$0\\\" >> {d}/stop-log\", \"stop-{{{{task}}}}\"]"
    );
    let proto = proto
        .replace(agent_line, &new_agent)
        .replace("timeout_sec = 10", "timeout_sec = 2");
    fs::write(&p, proto).unwrap();

    r.new_task("0001");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert_eq!(
        fs::read_to_string(r.sb.dir.join("stop-log")).unwrap(),
        "stop-0001\n"
    );

    let l = ledger(&r, "0001");
    assert_eq!(
        events(&l, Some("b")),
        [
            "stage_started",
            "attempt_started",
            "agent_run",
            "agent_stop",
            "attempt_failed",
            "attempt_started",
            "agent_run",
            "gate_result",
            "gate_result",
            "stage_passed"
        ]
    );
    let stop = l.iter().find(|e| e["event"] == "agent_stop").unwrap();
    assert_eq!(stop["attempt"], 1);
    assert_eq!(stop["exit_code"], 0);
    assert_eq!(stop["cmd"][3], "stop-0001");
    let run1 = l
        .iter()
        .find(|e| e["event"] == "agent_run" && e["stage"] == "b")
        .unwrap();
    assert_eq!(run1["timed_out"], true, "{run1}");
    // 時間切れにならなかった段階では実行しない
    assert_eq!(
        events(&l, None)
            .iter()
            .filter(|e| **e == "agent_stop")
            .count(),
        1
    );
}

/// 工程の setup_cmd は kojo new のあとに1回実行される(例: サンドボックスを作る)。
/// 失敗したらタスクは残し、終了コード 1 で知らせる。teardown_cmd は kojo new / run では実行しない。
#[test]
fn setup_cmd_runs_on_new() {
    let r = Repo::new("lg_setup", 1, false);
    let d = r.sb.dir.display().to_string();
    let p = r.root.join(".kojo/protocols/t.toml");
    let proto = fs::read_to_string(&p).unwrap().replacen(
        "version = \"0.1\"\n",
        &format!(
            "version = \"0.1\"\nsetup_cmd = [\"/bin/sh\", \"-c\", {:?}, \"x\", \"{{{{task}}}}\", \"{{{{worktree}}}}\"]\nteardown_cmd = [\"/bin/sh\", \"-c\", {:?}]\n",
            format!("echo \"$1 $2 $KOJO_TASK\" >> '{d}/setup.out'; if [ -f '{d}/fail-setup' ]; then echo broken >&2; exit 4; fi"),
            format!("echo x >> '{d}/teardown.out'")
        ),
        1,
    );
    fs::write(&p, proto).unwrap();

    r.new_task("0001");
    let wt = worktree(&r, "0001");
    assert_eq!(
        fs::read_to_string(r.sb.dir.join("setup.out")).unwrap(),
        format!("0001 {} 0001\n", wt.display())
    );
    let l = ledger(&r, "0001");
    assert_eq!(events(&l, None), ["task_created", "task_setup"]);
    assert_eq!(l[1]["ok"], true);
    assert_eq!(l[1]["cmd"][4], "0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    assert!(!r.sb.dir.join("teardown.out").exists());

    fs::write(r.sb.dir.join("fail-setup"), "").unwrap();
    let out = r.kojo(&["new", "0002", "--protocol", "t", "--goal", "x"]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("setup_cmd") && err.contains("broken"), "{err}");
    assert!(err.contains("タスクは作られています"), "{err}");
    let l = ledger(&r, "0002");
    assert_eq!(l[1]["event"], "task_setup");
    assert_eq!(
        (l[1]["ok"].clone(), l[1]["exit_code"].clone()),
        (false.into(), 4.into())
    );
}

/// ゲートで動いたコードが worktree を書き換えたら、コミットせずに止める。
#[test]
fn gate_tampering_is_recorded_and_not_committed() {
    let r = Repo::new("lg_tamper", 2, false);
    fs::write(
        r.root.join(".kojo/project.toml"),
        "[gates]\nbuild = [\"true\"]\ntest = [\"/bin/sh\", \"-c\", \"echo injected > A.md\"]\n",
    )
    .unwrap();
    r.new_task("0001");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(11), "{}", text(&out.stdout));
    assert!(text(&out.stdout).contains("worktree が変更されました"));
    let l = ledger(&r, "0001");
    let failed: Vec<&Value> = l
        .iter()
        .filter(|e| e["event"] == "attempt_failed")
        .collect();
    assert_eq!(failed.len(), 1, "やり直さない");
    assert_eq!(failed[0]["stage"], "b");
    assert_eq!(failed[0]["check"], "gate-tamper");
    assert!(
        !l.iter()
            .any(|e| e["event"] == "stage_passed" && e["stage"] == "b")
    );
    // 書き換えられた A.md はコミットされていない(段階 a の内容のまま)
    let wt = worktree(&r, "0001");
    let show = r.sb.git(&wt, &["show", "HEAD:A.md"]);
    assert_eq!(text(&show.stdout), "spec\n");
}

/// AI の出力(ここではゲートの標準エラー)に端末のエスケープシーケンスがあっても、
/// kojo run / kojo log / kojo status はそのまま端末に出さない。gate_prefix が空なら注意を出す。
#[test]
fn terminal_escapes_are_not_printed_raw() {
    let r = Repo::new("lg_escape", 1, false);
    fs::write(
        r.root.join(".kojo/project.toml"),
        "[gates]\nbuild = [\"true\"]\ntest = [\"/bin/sh\", \"-c\", \"printf '\\\\033[2J\\\\033]0;pwned\\\\007\\\\233m' >&2; exit 1\"]\n",
    )
    .unwrap();
    // 表示される欄(目的)にも入れる
    let out = r.kojo(&[
        "new",
        "0001",
        "--protocol",
        "t",
        "--goal",
        "足し算\x1b[2J\u{9b}m",
    ]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let run = r.kojo(&["run", "0001"]);
    assert_eq!(run.status.code(), Some(11));
    let log = r.kojo(&["log", "0001"]);
    let status = r.kojo(&["status", "0001"]);
    for (what, out) in [("run", &run), ("log", &log), ("status", &status)] {
        for bytes in [&out.stdout, &out.stderr] {
            let t = text(bytes);
            assert!(
                !t.contains('\x1b') && !t.contains('\x07') && !t.contains('\u{9b}'),
                "{what}: {t:?}"
            );
        }
    }
    let shown = text(&status.stdout) + &text(&log.stdout);
    assert!(shown.contains("\\x1b[2J"), "{shown}");
    assert!(shown.contains("\\u{9b}m"), "{shown}");
    // 隔離されていないことの注意
    assert!(
        text(&run.stderr).contains("gate_prefix が空"),
        "{}",
        text(&run.stderr)
    );
    // --json は JSON のエスケープのまま(読める JSON)
    let j = r.kojo(&["status", "0001", "--json"]);
    let v: Value = serde_json::from_slice(&j.stdout).unwrap();
    assert_eq!(v["task"], "0001");
}

/// kojo run が試行の途中で中断された(ここでは SIGKILL。Ctrl+C でも AI は別グループなので残る)。
/// 再開すると、残った AI のグループを止め、stop_cmd を実行してから、次の試行に進む。
fn interrupted_repo(name: &str, stop_script: &str) -> (Repo, PathBuf) {
    let r = Repo::new(name, 2, false);
    let d = r.sb.dir.clone();
    let ds = d.display().to_string();
    // 段階 b の試行 1 だけ、長く動く(中断されたあとも残る AI の代わり)
    fs::write(
        d.join("agent.sh"),
        format!(
            r#"#!/bin/sh
cat > /dev/null
case "$KOJO_STAGE" in
  a) echo spec > A.md ;;
  b)
    if [ "$KOJO_ATTEMPT" = 1 ]; then
      echo $$ > "{ds}/b1-started"
      sleep 30
      echo late > B.md
    fi
    echo impl > B.md ;;
  c) echo '{{"verdict":"PASS","findings":[]}}' > R.json ;;
esac
"#
        ),
    )
    .unwrap();
    let p = r.root.join(".kojo/protocols/t.toml");
    let proto = fs::read_to_string(&p).unwrap();
    let proto = proto.replacen(
        "[agents.fake]\nkind = \"command\"\n",
        &format!(
            "[agents.fake]\nkind = \"command\"\nstop_cmd = [\"/bin/sh\", \"-c\", {:?}]\n",
            stop_script.replace("DIR", &ds)
        ),
        1,
    );
    fs::write(&p, proto).unwrap();
    r.new_task("0001");

    let mut child =
        r.sb.command(env!("CARGO_BIN_EXE_kojo"), &r.root)
            .args(["run", "0001"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !d.join("b1-started").exists() {
        assert!(
            std::time::Instant::now() < until,
            "段階 b の試行 1 が始まらない"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    (r, d)
}

fn group_alive(pgid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", "--", &format!("-{pgid}")])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap()
        .success()
}

#[test]
fn resume_after_interruption_stops_leftover_agent() {
    let (r, d) = interrupted_repo("lg_interrupt", "echo $KOJO_ATTEMPT >> 'DIR/stopped'");
    let pgid = fs::read_to_string(r.task("0001").join("logs/b/attempt-1/agent.pgid")).unwrap();
    let pgid = pgid.split_whitespace().next().unwrap().to_string();
    assert!(
        group_alive(&pgid),
        "kojo を止めても AI は残っている(これを片付ける)"
    );

    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("中断された試行 1 の残りを片付けました"));
    assert!(!group_alive(&pgid), "残った AI を止めた");
    assert_eq!(fs::read_to_string(d.join("stopped")).unwrap(), "1\n");

    let l = ledger(&r, "0001");
    let c: Vec<&Value> = l
        .iter()
        .filter(|e| e["event"] == "interrupted_cleanup")
        .collect();
    assert_eq!(c.len(), 1);
    assert_eq!(c[0]["stage"], "b");
    assert_eq!(c[0]["attempt"], 1);
    assert_eq!(c[0]["stopped_groups"][0]["what"], "agent");
    assert_eq!(c[0]["exit_code"], 0);
    // 片付けのあとで試行 2 が動き、合格した
    let b: Vec<&str> = events(&l, Some("b"));
    let i = b.iter().position(|e| *e == "interrupted_cleanup").unwrap();
    assert_eq!(b[i + 1..i + 3], ["stage_started", "attempt_started"]);
    assert!(b.contains(&"stage_passed"));
    let wt = worktree(&r, "0001");
    assert_eq!(fs::read_to_string(wt.join("B.md")).unwrap(), "impl\n");
}

#[test]
fn failed_stop_cmd_on_resume_escalates() {
    let (r, _d) = interrupted_repo("lg_interrupt_fail", "echo cannot-stop >&2; exit 3");
    let out = r.kojo(&["run", "0001"]);
    assert_eq!(out.status.code(), Some(11), "{}", text(&out.stdout));
    let o = text(&out.stdout);
    assert!(
        o.contains("段階 b") && o.contains("中断された試行 1"),
        "{o}"
    );
    // 次の試行は始めない
    let l = ledger(&r, "0001");
    let b = events(&l, Some("b"));
    assert_eq!(b.last(), Some(&"escalated"));
    assert_eq!(b.iter().filter(|e| **e == "attempt_started").count(), 1);
    let st = r.stage_state("0001", 1);
    assert!(st.to_string().contains("中断された試行 1"), "{st}");
}

#[test]
fn stale_lists_escalated_and_protocol_cleanup_cmds() {
    let r = Repo::new("lg_stale_cleanup", 1, false);
    let p = r.root.join(".kojo/protocols/t.toml");
    let proto = fs::read_to_string(&p).unwrap().replacen(
        "version = \"0.1\"\n",
        "version = \"0.1\"\ncleanup_cmds = [[\"sbx\", \"rm\", \"kojo-{{task}}\"], [\"echo\", \"{{worktree}}\"]]\n",
        1,
    );
    fs::write(&p, proto).unwrap();
    r.new_task("0001");
    r.flag("fail-b");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(11));
    let wt = worktree(&r, "0001");
    let s = text(&r.kojo(&["status"]).stdout);
    assert!(s.contains("エスカレーションで止まっています"), "{s}");
    // 工程の片付けのあとに worktree の削除。置き換えが済んでいて、実行はしていない
    let i_rm = s.find("    sbx rm kojo-0001\n").expect(&s);
    let i_echo = s.find(&format!("    echo {}\n", wt.display())).expect(&s);
    let i_git = s.find("worktree remove").expect(&s);
    assert!(i_rm < i_echo && i_echo < i_git, "{s}");
    assert!(wt.is_dir());

    let out = r.kojo(&["status", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let c = &v["stale_worktrees"][0]["cleanup"];
    assert_eq!(c[0], "sbx rm kojo-0001", "{v}");
    assert_eq!(c.as_array().unwrap().len(), 3, "{v}");
}
