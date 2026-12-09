//! M9: kojo bench。偽の command エージェントと、偽の llama-server(local-llm)で比べる。

mod common;

use common::http::{llm_files_reply, serve};
use common::{Sandbox, repo::text};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// 簡単な CSV の読み取り(`"` で囲んだ欄、`""` に対応)。
fn parse_csv(s: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => row.push(std::mem::take(&mut field)),
            (false, '\n') => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (false, c) => field.push(c),
        }
    }
    rows
}

/// 列名 → 値 の表にする。
fn records(path: &Path) -> Vec<std::collections::BTreeMap<String, String>> {
    let rows = parse_csv(&fs::read_to_string(path).unwrap());
    let head = rows[0].clone();
    rows[1..]
        .iter()
        .map(|r| {
            assert_eq!(r.len(), head.len(), "{r:?}");
            head.iter().cloned().zip(r.iter().cloned()).collect()
        })
        .collect()
}

struct Bench {
    sb: Sandbox,
    root: PathBuf,
}

/// リポジトリ: 偽 command エージェントの工程 p-cmd と、local-llm の工程 p-llm、
/// 課題 good / bad / fail、隠しテスト(src/lib.rs に "pub fn add" があれば合格)。
fn setup(name: &str, llm_url: &str, repeat: u32) -> Bench {
    let sb = Sandbox::new(name);
    let root = sb.git_repo("repo");
    fs::write(root.join("README"), "hi\n").unwrap();
    sb.git(&root, &["add", "README"]);
    sb.git(&root, &["commit", "-q", "-m", "init"]);
    assert!(sb.kojo(&root, &["init"]).status.success());
    // ゲートにも隠しテストにも前置きが付く。前置きは PREFIXED と出してから本体を実行する
    fs::write(
        root.join(".kojo/project.toml"),
        r#"writable = ["src/"]
gate_prefix = ["/bin/sh", "-c", "echo PREFIXED; exec \"$@\"", "pfx"]
[gates]
test = ["/bin/sh", "-c", "test -f src/lib.rs"]
"#,
    )
    .unwrap();
    // 偽の command エージェント: タスク id で振る舞いを変える。claude の形の usage を出す
    let agent = sb.dir.join("agent.sh");
    fs::write(
        &agent,
        r#"#!/bin/sh
cat > /dev/null
case "$KOJO_TASK" in
  *-fail-*) exit 1 ;;
  *-bad-*) mkdir -p src; echo "wrong" > src/lib.rs ;;
  *) mkdir -p src; echo "pub fn add() {}" > src/lib.rs ;;
esac
echo '{"type":"result","total_cost_usd":0.01,"usage":{"input_tokens":100,"cache_creation_input_tokens":20,"cache_read_input_tokens":30,"output_tokens":7}}'
"#,
    )
    .unwrap();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
    let pdir = root.join(".kojo/protocols");
    fs::create_dir_all(pdir.join("prompts")).unwrap();
    fs::write(pdir.join("prompts/i.md"), "{{goal}}\n").unwrap();
    let stage = |agent: &str, extra: &str| {
        format!(
            "[[stage]]\nid = \"impl\"\nagent = \"{agent}\"\nprompt = \"prompts/i.md\"\noutputs = [\"src/lib.rs\"]\ngates = [\"test\"]\nmax_attempts = 1\ntimeout_sec = 10\n{extra}\n"
        )
    };
    fs::write(
        pdir.join("p-cmd.toml"),
        format!(
            "name = \"p-cmd\"\nversion = \"1\"\n{}[agents.fake]\nkind = \"command\"\ncmd = [{:?}]\n",
            stage("fake", ""),
            agent.display().to_string()
        ),
    )
    .unwrap();
    fs::write(
        pdir.join("p-llm.toml"),
        format!(
            "name = \"p-llm\"\nversion = \"1\"\n{}[agents.local]\nkind = \"local-llm\"\nendpoint = {llm_url:?}\nmodel = \"ai/test\"\n",
            stage("local", "context = [\"src/\"]")
        ),
    )
    .unwrap();
    // 承認のある工程(ベンチでは拒否される)
    fs::write(
        pdir.join("p-appr.toml"),
        format!(
            "name = \"p-appr\"\nversion = \"1\"\n{}approval = true\n[agents.fake]\nkind = \"command\"\ncmd = [{:?}]\n",
            stage("fake", ""),
            agent.display().to_string()
        ),
    )
    .unwrap();
    let bdir = root.join(".kojo/bench");
    fs::create_dir_all(bdir.join("h")).unwrap();
    fs::write(
        bdir.join("h/hidden.sh"),
        "grep -q 'pub fn add' src/lib.rs\n",
    )
    .unwrap();
    fs::write(
        bdir.join("calc.toml"),
        format!(
            r#"name = "calc"
repeat = {repeat}
protocols = ["p-cmd", "p-llm"]
hidden_timeout_sec = 10

[[task]]
id = "good"
goal = "足し算, カンマと \"引用\" 入り"
hidden_files = [{{ from = "h/hidden.sh", to = "tests/hidden.sh" }}]
hidden_test = ["sh", "tests/hidden.sh"]

[[task]]
id = "bad"
goal = "足し算"
hidden_files = [{{ from = "h/hidden.sh", to = "tests/hidden.sh" }}]
hidden_test = ["sh", "tests/hidden.sh"]

[[task]]
id = "fail"
goal = "足し算"
hidden_files = [{{ from = "h/hidden.sh", to = "tests/hidden.sh" }}]
hidden_test = ["sh", "tests/hidden.sh"]
"#
        ),
    )
    .unwrap();
    Bench { sb, root }
}

impl Bench {
    fn run(&self, file: &str) -> std::process::Output {
        self.sb.kojo(&self.root, &["bench", file])
    }
}

fn good_llm(n: usize) -> Vec<(u16, String)> {
    (0..n)
        .map(|_| {
            (
                200,
                llm_files_reply(&[("src/lib.rs", "pub fn add(a: i32) {}\n")]),
            )
        })
        .collect()
}

#[test]
fn bench_compares_protocols() {
    // local-llm は 3 課題 × 2 回 = 6 回呼ばれる
    let (url, h) = serve(good_llm(6));
    let b = setup("bench_ok", &url, 2);
    let out = b.run(".kojo/bench/calc.toml");
    assert!(
        out.status.success(),
        "{}\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let run = b.root.join(".kojo/bench-runs/calc-r1");
    let rs = records(&run.join("results.csv"));
    assert_eq!(rs.len(), 12, "3 課題 × 2 工程 × 2 回");
    let find = |task: &str, proto: &str, rep: &str| {
        rs.iter()
            .find(|r| r["task"] == task && r["protocol"] == proto && r["rep"] == rep)
            .unwrap_or_else(|| panic!("{task} {proto} {rep}"))
    };
    // 回 → 課題 → 工程 の順
    let order: Vec<String> = rs
        .iter()
        .map(|r| format!("{}/{}/{}", r["rep"], r["task"], r["protocol"]))
        .collect();
    assert_eq!(order[..3], ["1/good/p-cmd", "1/good/p-llm", "1/bad/p-cmd"]);

    let r = find("good", "p-cmd", "1");
    assert_eq!(r["kojo_task"], "calc-r1-good-p-cmd-1");
    assert_eq!(r["outcome"], "done");
    assert_eq!(r["hidden_pass"], "1");
    assert_eq!(r["attempts"], "1");
    assert_eq!(r["escalations"], "0");
    assert_eq!(r["claude_in_tokens"], "150", "入力 + キャッシュ");
    assert_eq!(r["claude_out_tokens"], "7");
    assert_eq!(r["claude_cost_usd"], "0.01");
    assert_eq!(r["local_in_tokens"], "", "取れない値は空欄");

    let r = find("bad", "p-cmd", "2");
    assert_eq!(
        (r["outcome"].as_str(), r["hidden_pass"].as_str()),
        ("done", "0")
    );
    assert!(r["note"].contains("隠しテスト"), "{}", r["note"]);

    let r = find("fail", "p-cmd", "1");
    assert_eq!(r["outcome"], "escalated");
    assert_eq!(r["stopped_stage"], "impl");
    assert_eq!(r["hidden_pass"], "0");
    assert_eq!(r["escalations"], "1");
    // 完了しなかった回は隠しテストを実行しない
    assert!(!run.join("hidden-logs/calc-r1-fail-p-cmd-1.stdout").exists());

    for task in ["good", "bad", "fail"] {
        let r = find(task, "p-llm", "1");
        assert_eq!(
            (r["outcome"].as_str(), r["hidden_pass"].as_str()),
            ("done", "1"),
            "{task}"
        );
        assert_eq!(r["local_in_tokens"], "10");
        assert_eq!(r["local_out_tokens"], "5");
        assert_eq!(r["claude_in_tokens"], "");
    }
    // 隠しテストは gate_prefix 付きで、AI に見せないファイルを worktree に置いて実行した
    let log = fs::read_to_string(run.join("hidden-logs/calc-r1-good-p-cmd-1.stdout")).unwrap();
    assert!(log.contains("PREFIXED"), "{log}");
    // local-llm には context と model が届いた(初めは src/ に何も無い)
    let bodies = h.join().unwrap();
    let req: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(req["model"], "ai/test");
    assert!(
        req["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("## 今のファイル")
    );
    // 隠しファイルは AI の作業中には無かった(git に追跡されていない場所にある)
    assert!(!bodies.iter().any(|b| b.contains("pub fn add' src/lib.rs")));

    // まとめ
    let ss = records(&run.join("summary.csv"));
    assert_eq!(ss.len(), 6);
    let s = |task: &str, proto: &str| {
        ss.iter()
            .find(|r| r["task"] == task && r["protocol"] == proto)
            .unwrap()
            .clone()
    };
    assert_eq!(s("good", "p-cmd")["hidden_pass_rate"], "1.000");
    assert_eq!(s("bad", "p-cmd")["hidden_pass_rate"], "0.000");
    assert_eq!(s("bad", "p-llm")["hidden_pass_rate"], "1.000");
    assert_eq!(s("fail", "p-cmd")["escalations"], "2");
    assert_eq!(s("fail", "p-cmd")["done"], "0");
    assert_eq!(s("good", "p-cmd")["mean_claude_in_tokens"], "150");
    assert_eq!(s("good", "p-cmd")["total_claude_cost_usd"], "0.0200");
    // 使った設定のコピー、画面のまとめ
    assert!(run.join("bench.toml").is_file());
    let o = text(&out.stdout);
    assert!(
        o.contains("good") && o.contains("2/2") && o.contains("0/2"),
        "{o}"
    );
    // gate_prefix があるので、隔離されていないという注意は出ない
    assert!(!text(&out.stderr).contains("gate_prefix が空"));
}

#[test]
fn second_run_does_not_overwrite() {
    let (url, h) = serve(good_llm(6));
    let b = setup("bench_r2", &url, 1);
    assert!(b.run(".kojo/bench/calc.toml").status.success());
    let r1 = b.root.join(".kojo/bench-runs/calc-r1/results.csv");
    let before = fs::read_to_string(&r1).unwrap();
    let out = b.run(".kojo/bench/calc.toml");
    assert!(out.status.success(), "{}", text(&out.stderr));
    h.join().unwrap();
    assert_eq!(fs::read_to_string(&r1).unwrap(), before);
    let rs = records(&b.root.join(".kojo/bench-runs/calc-r2/results.csv"));
    assert_eq!(rs.len(), 6);
    assert!(rs.iter().all(|r| r["kojo_task"].starts_with("calc-r2-")));
}

#[test]
fn refuses_protocol_with_approval() {
    let b = setup("bench_appr", "http://127.0.0.1:9/v1/chat/completions", 1);
    let f = b.root.join(".kojo/bench/calc.toml");
    let t = fs::read_to_string(&f)
        .unwrap()
        .replace("\"p-llm\"]", "\"p-appr\"]");
    fs::write(&f, t).unwrap();
    let out = b.run(".kojo/bench/calc.toml");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("承認のある段階"),
        "{}",
        text(&out.stderr)
    );
    // 何も始めていない
    assert!(!b.root.join(".kojo/bench-runs").exists());
    assert!(!b.root.join(".kojo/tasks").read_dir().unwrap().any(|_| true));
}

#[test]
fn refuses_tracked_hidden_file() {
    let b = setup("bench_tracked", "http://127.0.0.1:9/v1/chat/completions", 1);
    // 隠しテストをリポジトリに入れてしまった(worktree に入って AI に見える)
    fs::create_dir_all(b.root.join("hidden")).unwrap();
    fs::write(b.root.join("hidden/h.sh"), "true\n").unwrap();
    b.sb.git(&b.root, &["add", "hidden/h.sh"]);
    b.sb.git(&b.root, &["commit", "-q", "-m", "oops"]);
    let f = b.root.join(".kojo/bench/calc2.toml");
    fs::write(
        &f,
        "name = \"c2\"\nprotocols = [\"p-cmd\"]\n[[task]]\nid = \"t\"\ngoal = \"g\"\nhidden_files = [{ from = \"../../hidden/h.sh\", to = \"h.sh\" }]\nhidden_test = [\"true\"]\n",
    )
    .unwrap();
    // `..` は使えない
    let out = b.run(".kojo/bench/calc2.toml");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("`..`"), "{}", text(&out.stderr));
    // リポジトリの中に置いた bench から、追跡されたファイルを指す
    fs::write(
        b.root.join("hidden/b.toml"),
        "name = \"c3\"\nprotocols = [\"p-cmd\"]\n[[task]]\nid = \"t\"\ngoal = \"g\"\nhidden_files = [{ from = \"h.sh\", to = \"h.sh\" }]\nhidden_test = [\"true\"]\n",
    )
    .unwrap();
    let out = b.run("hidden/b.toml");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("追跡されています"),
        "{}",
        text(&out.stderr)
    );
    assert!(!b.root.join(".kojo/bench-runs").exists());
}

#[test]
fn hidden_file_is_not_written_through_symlink() {
    // AI が tests を外へのシンボリックリンクにした場合、隠しファイルをそこへ書かない
    let b = setup("bench_link", "http://127.0.0.1:9/v1/chat/completions", 1);
    let outside = b.sb.dir.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let agent = b.sb.dir.join("agent.sh");
    let script = fs::read_to_string(&agent).unwrap().replace(
        "cat > /dev/null\n",
        &format!("cat > /dev/null\nln -s {} tests\n", outside.display()),
    );
    fs::write(&agent, script).unwrap();
    // writable に tests も足す(リンクを作っても writable の検査で落ちないように)
    let p = b.root.join(".kojo/project.toml");
    let t = fs::read_to_string(&p)
        .unwrap()
        .replace("writable = [\"src/\"]", "writable = [\"src/\", \"tests\"]");
    fs::write(&p, t).unwrap();
    let f = b.root.join(".kojo/bench/calc.toml");
    let t = fs::read_to_string(&f)
        .unwrap()
        .replace("[\"p-cmd\", \"p-llm\"]", "[\"p-cmd\"]");
    fs::write(&f, t).unwrap();
    let out = b.run(".kojo/bench/calc.toml");
    assert!(out.status.success(), "{}", text(&out.stderr));
    let rs = records(&b.root.join(".kojo/bench-runs/calc-r1/results.csv"));
    let r = rs.iter().find(|r| r["task"] == "good").unwrap();
    assert_eq!(r["outcome"], "done");
    assert_eq!(r["hidden_pass"], "0");
    assert!(r["note"].contains("シンボリックリンク"), "{}", r["note"]);
    assert!(!outside.join("hidden.sh").exists(), "外に書かれた");
}

/// 工程の setup_cmd はタスクを作ったあと AI より先に、teardown_cmd は各回の終わりに実行される。
/// setup_cmd が失敗した回は AI を動かさず、それでも teardown_cmd は実行する。
#[test]
fn setup_and_teardown_cmd_wrap_each_run() {
    let (url, h) = serve(vec![]);
    let b = setup("bench_hooks", &url, 1);
    let log = b.sb.dir.join("hooks.log");
    let agent = b.sb.dir.join("agent.sh");
    let log_s = log.display().to_string();
    let rec = |what: &str| format!("echo \"{what}\" >> '{log_s}'");
    let teardown = format!(
        "teardown_cmd = [\"/bin/sh\", \"-c\", {:?}, \"x\", \"{{{{task}}}}\"]\n",
        rec("teardown $1")
    );
    let agent_cmd = format!(
        "[agents.fake]\nkind = \"command\"\ncmd = [\"/bin/sh\", \"-c\", {:?}]\n",
        format!("{}; exec '{}'", rec("agent $KOJO_TASK"), agent.display())
    );
    let stage = "[[stage]]\nid = \"impl\"\nagent = \"fake\"\nprompt = \"prompts/i.md\"\noutputs = [\"src/lib.rs\"]\ngates = [\"test\"]\nmax_attempts = 1\ntimeout_sec = 10\n";
    let pdir = b.root.join(".kojo/protocols");
    fs::write(
        pdir.join("p-hook.toml"),
        format!(
            "name = \"p-hook\"\nversion = \"1\"\nsetup_cmd = [\"/bin/sh\", \"-c\", {:?}, \"x\", \"{{{{task}}}}\", \"{{{{worktree}}}}\"]\n{teardown}{stage}{agent_cmd}",
            rec("setup $1 $2 $KOJO_TASK")
        ),
    )
    .unwrap();
    fs::write(
        pdir.join("p-badsetup.toml"),
        format!(
            "name = \"p-badsetup\"\nversion = \"1\"\nsetup_cmd = [\"/bin/sh\", \"-c\", \"echo no-sandbox >&2; exit 3\"]\n{teardown}{stage}{agent_cmd}"
        ),
    )
    .unwrap();
    fs::write(
        b.root.join(".kojo/bench/hooks.toml"),
        r#"name = "hooks"
protocols = ["p-hook", "p-badsetup"]
hidden_timeout_sec = 10

[[task]]
id = "good"
goal = "足し算"
hidden_files = [{ from = "h/hidden.sh", to = "tests/hidden.sh" }]
hidden_test = ["sh", "tests/hidden.sh"]
"#,
    )
    .unwrap();
    let out = b.run(".kojo/bench/hooks.toml");
    assert!(out.status.success(), "{}", text(&out.stderr));
    h.join().unwrap();

    let lines: Vec<String> = fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(String::from)
        .collect();
    let t = "hooks-r1-good-p-hook-1";
    let bad = "hooks-r1-good-p-badsetup-1";
    assert_eq!(lines.len(), 4, "{lines:?}");
    // setup: {{task}} と {{worktree}} が埋まり、KOJO_TASK も渡る
    let (head, tail) = lines[0].split_at(format!("setup {t} ").len());
    assert_eq!(head, format!("setup {t} "));
    let wt = tail.strip_suffix(&format!(" {t}")).expect(&lines[0]);
    assert!(
        Path::new(wt).is_absolute() && Path::new(wt).is_dir(),
        "{wt}"
    );
    assert_eq!(
        lines[1..],
        [
            format!("agent {t}"),
            format!("teardown {t}"),
            // setup が失敗した回: AI は呼ばれず、teardown は実行された
            format!("teardown {bad}"),
        ]
    );

    let rs = records(&b.root.join(".kojo/bench-runs/hooks-r1/results.csv"));
    let r = &rs[0];
    assert_eq!(
        (r["outcome"].as_str(), r["hidden_pass"].as_str()),
        ("done", "1")
    );
    let r = &rs[1];
    assert_eq!(
        (r["outcome"].as_str(), r["hidden_pass"].as_str()),
        ("error", "0")
    );
    assert!(r["note"].contains("setup_cmd"), "{}", r["note"]);
    // 記録帳と出力の保存
    let tdir = b.root.join(".kojo/tasks").join(bad);
    let ledger = fs::read_to_string(tdir.join("ledger.jsonl")).unwrap();
    let ev: Vec<serde_json::Value> = ledger
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let setup_ev = ev.iter().find(|e| e["event"] == "task_setup").unwrap();
    assert_eq!(setup_ev["ok"], false);
    assert_eq!(setup_ev["exit_code"], 3);
    assert!(
        ev.iter()
            .any(|e| e["event"] == "task_teardown" && e["ok"] == true)
    );
    assert!(!ev.iter().any(|e| e["event"] == "agent_run"));
    assert_eq!(
        fs::read_to_string(tdir.join("hooks/setup.stderr")).unwrap(),
        "no-sandbox\n"
    );
}
