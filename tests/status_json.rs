//! 画面(kojo.nvim)用: `kojo status --json`、承認・却下の `--expect`、`base_commit`。

mod common;

use common::repo::{Repo, text};
use serde_json::Value;
use std::fs;

fn json(r: &Repo, args: &[&str]) -> Value {
    let out = r.kojo(args);
    assert!(out.status.success(), "{}", text(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {}", text(&out.stdout)))
}

/// 段階 a(承認が必要)で止まったタスク 0001。
fn awaiting(name: &str) -> Repo {
    let r = Repo::new(name, 2, true);
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    r
}

fn digest(r: &Repo) -> String {
    json(r, &["status", "--json", "0001"])["stages"][0]["outputs_digest"]
        .as_str()
        .expect("承認待ちなのに outputs_digest が無い")
        .to_string()
}

#[test]
fn list_json() {
    let r = awaiting("sj_list");
    // 2つ目: 段階 a が失敗してエスカレーション
    r.flag("fail-a");
    r.new_task("0002");
    assert_eq!(r.kojo(&["run", "0002"]).status.code(), Some(11));
    // 3つ目: 壊れたタスク(state.json が無い)
    fs::create_dir_all(r.root.join(".kojo/tasks/broken")).unwrap();

    let v = json(&r, &["status", "--json"]);
    let tasks = v["tasks"].as_array().unwrap();
    let ids: Vec<&str> = tasks.iter().map(|t| t["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["0001", "0002", "broken"]);
    assert_eq!(tasks[0]["summary"], "a: 承認待ち");
    assert_eq!(tasks[0]["awaiting_approval"], serde_json::json!(["a"]));
    assert_eq!(tasks[0]["goal"], "足し算");
    assert!(tasks[1]["summary"].as_str().unwrap().starts_with("a: "));
    assert_eq!(tasks[1]["awaiting_approval"], serde_json::json!([]));
    assert!(tasks[2]["error"].is_string() && tasks[2]["summary"].is_null());
    assert!(v["stale_worktrees"].is_array());
    // --json の出力は1行の JSON だけ(画面がそのまま読む)
    let out = r.kojo(&["status", "--json"]);
    assert_eq!(text(&out.stdout).trim_end().lines().count(), 1);
}

#[test]
fn detail_json() {
    let r = awaiting("sj_detail");
    let v = json(&r, &["status", "--json", "0001"]);
    assert_eq!(v["task"], "0001");
    assert_eq!(v["goal"], "足し算");
    assert_eq!(v["protocol"]["name"], "t");
    assert_eq!(v["worktree_exists"], true);
    assert_eq!(v["branch"], "kojo/0001");
    let st = v["stages"].as_array().unwrap();
    assert_eq!(st.len(), 3);
    let a = &st[0];
    assert_eq!(a["id"], "a");
    assert_eq!(a["state"]["state"], "awaiting_approval");
    assert_eq!(a["label"], "承認待ち");
    assert_eq!(a["attempts_used"], 1);
    assert_eq!(a["max_attempts"], 1);
    assert_eq!(a["approval"], true);
    assert_eq!(a["outputs"], serde_json::json!(["A.md"]));
    assert_eq!(a["missing_evidence"], serde_json::json!([]));
    assert!(
        a["handoff_dir"]
            .as_str()
            .unwrap()
            .ends_with(".kojo/tasks/0001/handoffs/a")
    );
    assert!(
        a["latest_log_dir"]
            .as_str()
            .unwrap()
            .ends_with("logs/a/attempt-1")
    );
    assert_eq!(a["outputs_digest"].as_str().unwrap().len(), 40);
    // まだの段階: digest もログも無い
    assert_eq!(st[1]["state"]["state"], "pending");
    assert!(st[1]["outputs_digest"].is_null() && st[1]["latest_log_dir"].is_null());
    assert_eq!(st[1]["gates"], serde_json::json!(["build", "test"]));

    // 足りない証拠: handoff から成果物が無くなった(名前を変えて退避する。消さない)
    let h = r.task("0001").join("handoffs/a");
    fs::rename(h.join("A.md"), h.join("A.md.moved")).unwrap();
    let v = json(&r, &["status", "--json", "0001"]);
    assert_eq!(
        v["stages"][0]["missing_evidence"],
        serde_json::json!(["A.md"])
    );
    // 成果物が足りないときは digest を出さない
    assert!(v["stages"][0]["outputs_digest"].is_null());
}

#[test]
fn detail_json_unknown_task_is_error() {
    let r = Repo::new("sj_unknown", 1, false);
    let out = r.kojo(&["status", "--json", "nope"]);
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
}

#[test]
fn approve_with_matching_expect() {
    let r = awaiting("sj_expect_ok");
    let d = digest(&r);
    let out = r.kojo(&["approve", "0001", "a", "--by", "alice", "--expect", &d]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(r.stage_state("0001", 0)["state"], "approved");
}

#[test]
fn approve_with_stale_expect_is_refused() {
    let r = awaiting("sj_expect_stale");
    let d = digest(&r);
    // 画面で見たあとで、成果物が変わった
    fs::write(r.task("0001").join("handoffs/a/A.md"), "changed\n").unwrap();
    let out = r.kojo(&["approve", "0001", "a", "--by", "alice", "--expect", &d]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("変わっています"),
        "{}",
        text(&out.stderr)
    );
    assert!(!r.task("0001").join("approvals/a.json").exists());
    assert_eq!(r.stage_state("0001", 0)["state"], "awaiting_approval");

    // 却下も同じ
    let out = r.kojo(&[
        "reject", "0001", "a", "--by", "alice", "--reason", "x", "--expect", &d,
    ]);
    assert!(!out.status.success());
    assert!(!r.task("0001").join("approvals/a.json").exists());

    // でたらめな値も拒否
    let out = r.kojo(&["approve", "0001", "a", "--by", "alice", "--expect", "abc"]);
    assert!(!out.status.success());
    assert!(!r.task("0001").join("approvals/a.json").exists());
}

#[test]
fn reject_with_matching_expect() {
    let r = awaiting("sj_reject");
    let d = digest(&r);
    let out = r.kojo(&[
        "reject",
        "0001",
        "a",
        "--by",
        "alice",
        "--reason",
        "やり直し",
        "--expect",
        &d,
    ]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(r.stage_state("0001", 0)["state"], "rejected");
}

#[test]
fn digest_depends_on_attempt_and_content() {
    // 同じ中身でも、別のタスク(試行・タスク ID が違う)なら digest は違う
    let r = Repo::new("sj_digest", 2, true);
    r.new_task("0001");
    r.new_task("0002");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    assert_eq!(r.kojo(&["run", "0002"]).status.code(), Some(10));
    let d1 = digest(&r);
    let d2 = json(&r, &["status", "--json", "0002"])["stages"][0]["outputs_digest"].clone();
    assert_ne!(Value::String(d1.clone()), d2);
    // 他のタスクの digest では承認できない
    let out = r.kojo(&[
        "approve",
        "0001",
        "a",
        "--by",
        "alice",
        "--expect",
        d2.as_str().unwrap(),
    ]);
    assert!(!out.status.success());
}

#[test]
fn base_commit_is_recorded() {
    let r = Repo::new("sj_base", 1, false);
    let head = text(&r.sb.git(&r.root, &["rev-parse", "HEAD"]).stdout)
        .trim()
        .to_string();
    r.new_task("0001");
    assert_eq!(r.state("0001")["base_commit"], head.as_str());
    let v = json(&r, &["status", "--json", "0001"]);
    assert_eq!(v["base_commit"], head.as_str());
    let ledger = fs::read_to_string(r.task("0001").join("ledger.jsonl")).unwrap();
    let first: Value = serde_json::from_str(ledger.lines().next().unwrap()).unwrap();
    assert_eq!(first["base_commit"], head.as_str());
    // worktree はそのコミットから作られている
    let wt = v["worktree"].as_str().unwrap();
    let wt_head = r.sb.git(std::path::Path::new(wt), &["rev-parse", "HEAD"]);
    assert_eq!(text(&wt_head.stdout).trim(), head);
}

#[test]
fn old_state_without_base_commit_still_loads() {
    let r = Repo::new("sj_old", 1, false);
    r.new_task("0001");
    let p = r.task("0001").join("state.json");
    let mut st: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    st.as_object_mut().unwrap().remove("base_commit");
    fs::write(&p, serde_json::to_string(&st).unwrap()).unwrap();
    let v = json(&r, &["status", "--json", "0001"]);
    assert!(v["base_commit"].is_null());
    // 進めることもできる
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
}

#[test]
fn approver_is_shown_after_done() {
    // a(承認が必要)→ b → c → accept(AI のいない承認だけの段階)
    let r = Repo::with("sj_approver", 2, true, true);
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    let st = |r: &Repo| json(r, &["status", "--json", "0001"])["stages"].clone();
    // 承認待ち: まだ承認者は無い
    assert!(st(&r)[0]["approved_by"].is_null());
    assert!(
        r.kojo(&["approve", "0001", "a", "--by", "alice"])
            .status
            .success()
    );
    // 承認済み(state.json に by がある)
    assert_eq!(st(&r)[0]["approved_by"], "alice");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    assert!(
        r.kojo(&["approve", "0001", "accept", "--by", "bob"])
            .status
            .success()
    );
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    // 完了したあと: state.json からは消えるが、記録帳から出す
    let s = st(&r);
    assert_eq!(s[0]["state"]["state"], "done");
    assert_eq!(s[0]["approved_by"], "alice");
    assert_eq!(s[3]["approved_by"], "bob");
    // 承認の無い段階には出さない
    assert!(s[1]["approved_by"].is_null() && s[2]["approved_by"].is_null());

    // 文字の status も同じ。AI のいない段階には試行を出さない
    let out = r.kojo(&["status", "0001"]);
    let t = text(&out.stdout);
    let line = |id: &str| {
        t.lines()
            .find(|l| l.trim_start().starts_with(&format!("{id} ")))
            .unwrap_or_else(|| panic!("{id}: {t}"))
            .to_string()
    };
    assert!(
        line("a").contains("承認: alice") && line("a").contains("1 回目で合格(最大 1 回)"),
        "{t}"
    );
    assert!(
        line("accept").contains("承認: bob") && !line("accept").contains("試行"),
        "{t}"
    );
    assert!(!line("b").contains("承認"), "{t}");
    assert!(!t.contains("試行 "), "数字だけの表示が残っていない: {t}");
}

#[test]
fn attempts_are_described_in_words() {
    let r = Repo::new("sj_attempts", 2, true);
    // 0001: a が承認待ち、b は未着手
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    let t = text(&r.kojo(&["status", "0001"]).stdout);
    let line = |t: &str, id: &str| {
        t.lines()
            .find(|l| l.trim_start().starts_with(&format!("{id} ")))
            .unwrap_or_else(|| panic!("{id}: {t}"))
            .to_string()
    };
    assert!(line(&t, "a").contains("1 回目で合格(最大 1 回)"), "{t}");
    assert!(
        line(&t, "b").contains("最大 2 回") && !line(&t, "b").contains("回目"),
        "{t}"
    );
    // 0002: a が失敗して止まった
    r.flag("fail-a");
    r.new_task("0002");
    assert_eq!(r.kojo(&["run", "0002"]).status.code(), Some(11));
    let t = text(&r.kojo(&["status", "0002"]).stdout);
    assert!(
        line(&t, "a").contains("1 回試して止まった(最大 1 回)"),
        "{t}"
    );
}

/// 画面に出すトークンの目安・段階のコミット・担当した AI。
#[test]
fn usage_commit_and_agent_are_shown() {
    let r = Repo::new("sj_usage", 2, false);
    // 段階 a は usage を出さない。b は試行 1 が失敗、試行 2 で合格(どちらも usage を出す)。c は合格
    fs::write(
        r.sb.dir.join("agent.sh"),
        r#"#!/bin/sh
cat > /dev/null
u='{"type":"result","result":"見た結果: 問題ありません","total_cost_usd":0.25,"usage":{"input_tokens":100,"output_tokens":10},"modelUsage":{"claude-test-model":{"inputTokens":100}}}'
case "$KOJO_STAGE" in
  a) echo spec > A.md ;;
  b) echo "$u"; mkdir -p src; echo "pub fn add() {}" > src/lib.rs
     if [ "$KOJO_ATTEMPT" = 1 ]; then exit 1; fi
     echo impl > B.md ;;
  c) echo "$u"; echo '{"verdict":"PASS","findings":[]}' > R.json ;;
esac
"#,
    )
    .unwrap();
    r.new_task("0001");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(0));
    let v = json(&r, &["status", "--json", "0001"]);
    let s = &v["stages"];
    assert!(s[0].get("usage").is_none(), "usage の無い段階には出さない");
    assert_eq!(s[1]["usage"]["claude_in_tokens"], 200, "試行 2 回分の合計");
    assert_eq!(s[1]["usage"]["claude_out_tokens"], 20);
    assert_eq!(s[1]["usage"]["claude_cost_usd"], 0.5);
    assert!(s[1]["usage"].get("local_in_tokens").is_none());
    assert_eq!(s[2]["usage"]["claude_in_tokens"], 100);
    assert_eq!(v["usage"]["claude_in_tokens"], 300);
    assert_eq!(v["usage"]["claude_cost_usd"], 0.75);
    // 担当した AI
    assert_eq!(s[1]["agent"], "fake");
    assert_eq!(s[1]["agent_kind"], "command");
    assert_eq!(s[1]["sandboxed"], false);
    assert_eq!(s[1]["models"], serde_json::json!(["claude-test-model"]));
    assert!(s[0].get("models").is_none());
    // 段階ごとのコミット(a → b → c の順)
    let wt = std::path::PathBuf::from(v["worktree"].as_str().unwrap());
    let rev = |x: &str| {
        text(&r.sb.git(&wt, &["rev-parse", x]).stdout)
            .trim()
            .to_string()
    };
    assert_eq!(s[2]["commit"], rev("HEAD"));
    assert_eq!(s[1]["commit"], rev("HEAD~1"));
    assert_eq!(s[0]["commit"], rev("HEAD~2"));
}
