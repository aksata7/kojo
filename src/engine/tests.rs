//! engine のテスト。AI の代わりに、決まったファイルを書くだけの偽のエージェント(シェルスクリプト)を使う。
//! 本物の AI を呼ぶ経路が無いことを、偽の `claude`(呼ばれたら印を書く)で毎回確かめる(§9.1)。

use super::*;
use crate::testutil::unique_dir;
use std::os::unix::fs::PermissionsExt;

struct Env {
    dir: PathBuf,
    wt: PathBuf,
    task: PathBuf,
    marker: PathBuf,
    base_env: Vec<(String, String)>,
}

impl Env {
    fn new(name: &str) -> Env {
        let dir = unique_dir(name);
        let wt = dir.join("wt");
        let task = dir.join("task");
        let bin = dir.join("bin");
        fs::create_dir_all(&wt).unwrap();
        fs::create_dir_all(&task).unwrap();
        fs::create_dir_all(&bin).unwrap();
        // 本物と同じく worktree は git の作業ディレクトリ(ゲートの前後の比較に git status を使う)
        let ok = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&wt)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let marker = dir.join("CLAUDE_WAS_CALLED");
        let fake = bin.join("claude");
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nexit 99\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let base_env = vec![
            ("PATH".into(), format!("{}:/usr/bin:/bin", bin.display())),
            (
                "HOME".into(),
                dir.join("home").to_string_lossy().into_owned(),
            ),
            ("LANG".into(), "C.UTF-8".into()),
            ("KOJO_TEST_SECRET".into(), "do-not-pass".into()),
            ("ANTHROPIC_API_KEY".into(), "sk-test-not-real".into()),
        ];
        Env {
            dir,
            wt,
            task,
            marker,
            base_env,
        }
    }

    /// 偽のエージェントを置き、そのパスを返す。標準入力(指示)を prompt-<試行> に、
    /// 環境変数を env-<試行> に保存してから `body` を実行する。
    fn agent(&self, body: &str) -> String {
        let p = self.dir.join("agent.sh");
        fs::write(
            &p,
            format!(
                "#!/bin/sh\ncat > \"prompt-$KOJO_ATTEMPT\"\nenv > \"env-$KOJO_ATTEMPT\"\n{body}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn run(&self, proto: &Protocol, project: &Project, idx: usize, template: &str) -> StageReport {
        self.try_run(proto, project, idx, template).unwrap()
    }

    fn try_run(
        &self,
        proto: &Protocol,
        project: &Project,
        idx: usize,
        template: &str,
    ) -> Result<StageReport, String> {
        run_stage(&StageCtx {
            task_id: "0001",
            goal: "足し算を作る",
            protocol: proto,
            project,
            stage_index: idx,
            prompt_template: Some(template),
            worktree: &self.wt,
            git_dir: &self.wt.join(".git"),
            task_dir: &self.task,
            base_env: &self.base_env,
            kill_grace: Duration::from_millis(200),
        })
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.dir.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert!(
                !self.marker.exists(),
                "偽の claude が呼ばれた(本物の AI を呼ぶ経路がある)"
            );
        }
    }
}

/// 1段階: outputs 2つ、ゲート 2つ。
fn one_stage(agent: &str, extra: &str) -> Protocol {
    Protocol::parse(&format!(
        r#"
name = "t"
version = "1"
[[stage]]
id = "impl"
agent = "fake"
prompt = "p.md"
outputs = ["A.md", "sub/B.md"]
gates = ["build", "test"]
max_attempts = 2
timeout_sec = 5
{extra}
[agents.fake]
kind = "command"
cmd = [{agent:?}]
"#
    ))
    .unwrap()
}

fn project(gates: &[(&str, &str)]) -> Project {
    Project {
        gates: gates
            .iter()
            .map(|(n, script)| {
                (
                    n.to_string(),
                    vec!["/bin/sh".into(), "-c".into(), script.to_string()],
                )
            })
            .collect(),
        writable: vec![],
        gate_prefix: vec![],
    }
}

fn ok_project() -> Project {
    project(&[
        ("build", "echo build >> ../gates_ran"),
        ("test", "echo test >> ../gates_ran"),
    ])
}

const WRITE_BOTH: &str = "mkdir -p sub; echo a > A.md; echo b > sub/B.md";

fn escalated(r: &StageReport) -> &str {
    match &r.outcome {
        StageOutcome::Escalated { reason } => reason,
        StageOutcome::Passed => panic!("合格してしまった"),
    }
}

#[test]
fn passes_first_attempt_with_multiple_outputs_and_gates() {
    let e = Env::new("eng_pass");
    let proto = one_stage(&e.agent(WRITE_BOTH), "");
    let r = e.run(
        &proto,
        &ok_project(),
        0,
        "目的: {{goal}} / 段階 {{stage}} / 作るもの {{outputs}}",
    );
    assert_eq!(r.outcome, StageOutcome::Passed);
    assert_eq!(r.attempts.len(), 1);
    assert_eq!(e.read("gates_ran"), "build\ntest\n");
    // 指示は標準入力で渡る
    assert_eq!(
        e.read("wt/prompt-1"),
        "目的: 足し算を作る / 段階 impl / 作るもの A.md, sub/B.md"
    );
    // 成果物は handoff と試行の記録にコピーされる
    assert_eq!(e.read("task/handoffs/impl/A.md"), "a\n");
    assert_eq!(e.read("task/handoffs/impl/sub/B.md"), "b\n");
    assert_eq!(e.read("task/logs/impl/attempt-1/outputs/sub/B.md"), "b\n");
    assert!(e.task.join("logs/impl/attempt-1/agent.stdout").is_file());
    assert!(
        e.task
            .join("logs/impl/attempt-1/gate-test.stdout")
            .is_file()
    );
}

#[test]
fn agent_env_is_restricted() {
    let e = Env::new("eng_env");
    let proto = one_stage(&e.agent(WRITE_BOTH), "");
    let r = e.run(&proto, &ok_project(), 0, "x");
    let env = e.read("wt/env-1");
    assert!(!env.contains("KOJO_TEST_SECRET"), "{env}");
    assert!(!env.contains("ANTHROPIC_API_KEY"), "{env}");
    assert!(env.contains("HOME=") && env.contains("LANG=C.UTF-8"));
    assert!(env.contains("KOJO_STAGE=impl") && env.contains("KOJO_ATTEMPT=1"));
    // 記録用の名前の一覧にも、渡していないものは入らない
    let names = &r.attempts[0].agent.as_ref().unwrap().env_names;
    assert_eq!(
        names,
        &[
            "HOME",
            "KOJO_ATTEMPT",
            "KOJO_STAGE",
            "KOJO_TASK",
            "LANG",
            "PATH"
        ]
    );
}

#[test]
fn retry_then_pass_with_feedback() {
    let e = Env::new("eng_retry");
    // 1回目は sub/B.md を作らない
    let agent = e.agent(
        "echo a > A.md; if [ \"$KOJO_ATTEMPT\" = 2 ]; then mkdir -p sub; echo b > sub/B.md; fi",
    );
    let proto = one_stage(&agent, "");
    let r = e.run(&proto, &ok_project(), 0, "go {{feedback}}");
    assert_eq!(r.outcome, StageOutcome::Passed);
    assert_eq!(r.attempts.len(), 2);
    assert!(r.attempts[0].failures[0].contains("sub/B.md"));
    // 1回目は成果物が足りないので、ゲートは実行されない
    assert!(r.attempts[0].gates.is_empty());
    let p2 = e.read("wt/prompt-2");
    assert!(
        p2.contains("前回(試行 1)の失敗") && p2.contains("sub/B.md"),
        "{p2}"
    );
    assert_eq!(e.read("wt/prompt-1"), "go ");
    assert!(e.task.join("logs/impl/attempt-1/failures.txt").is_file());
}

#[test]
fn feedback_appended_when_template_has_no_placeholder() {
    let e = Env::new("eng_feedback_append");
    let agent = e.agent(
        "echo a > A.md; if [ \"$KOJO_ATTEMPT\" = 2 ]; then mkdir -p sub; echo b > sub/B.md; fi",
    );
    let r = e.run(&one_stage(&agent, ""), &ok_project(), 0, "go");
    assert_eq!(r.outcome, StageOutcome::Passed);
    let p2 = e.read("wt/prompt-2");
    assert!(p2.starts_with("go\n\n## 前回(試行 1)の失敗"), "{p2}");
}

#[test]
fn escalates_when_output_always_missing() {
    let e = Env::new("eng_missing");
    let proto = one_stage(&e.agent("echo a > A.md"), "");
    let r = e.run(&proto, &ok_project(), 0, "x");
    let reason = escalated(&r);
    assert!(
        reason.contains("2 回") && reason.contains("sub/B.md"),
        "{reason}"
    );
    assert_eq!(r.attempts.len(), 2);
    assert!(!e.task.join("handoffs/impl").exists());
    assert!(!e.dir.join("gates_ran").exists());
}

#[test]
fn second_gate_failure_fails_and_is_reported() {
    let e = Env::new("eng_gate2");
    let proto = one_stage(&e.agent(WRITE_BOTH), "");
    let p = project(&[
        ("build", "echo build >> ../gates_ran"),
        (
            "test",
            "echo test >> ../gates_ran; echo TESTFAIL-MARKER >&2; exit 1",
        ),
    ]);
    let r = e.run(&proto, &p, 0, "{{feedback}}");
    escalated(&r);
    assert_eq!(e.read("gates_ran"), "build\ntest\nbuild\ntest\n");
    let p2 = e.read("wt/prompt-2");
    assert!(
        p2.contains("ゲート test が不合格") && p2.contains("TESTFAIL-MARKER"),
        "{p2}"
    );
    assert!(p2.contains("終了コード 1"));
    assert!(!e.task.join("handoffs/impl").exists());
}

#[test]
fn first_gate_failure_skips_later_gates() {
    let e = Env::new("eng_gate1");
    let proto = one_stage(&e.agent(WRITE_BOTH), "");
    let p = project(&[("build", "exit 2"), ("test", "echo test >> ../gates_ran")]);
    let r = e.run(&proto, &p, 0, "x");
    escalated(&r);
    assert!(!e.dir.join("gates_ran").exists());
    assert_eq!(r.attempts[0].gates.len(), 1);
}

#[test]
fn gate_missing_timeout_signal_all_fail() {
    for (i, (name, gate_argv)) in [
        ("missing", vec!["/nonexistent/kojo-gate"]),
        ("slow", vec!["sleep", "100"]),
        ("killed", vec!["/bin/sh", "-c", "kill -KILL $$"]),
    ]
    .into_iter()
    .enumerate()
    {
        let e = Env::new(&format!("eng_gate_kind{i}"));
        let proto = one_stage(&e.agent(WRITE_BOTH), "").clone();
        let mut proto = proto;
        proto.stages[0].timeout_sec = Some(1);
        proto.stages[0].max_attempts = Some(1);
        let mut p = ok_project();
        p.gates.insert(
            "test".into(),
            gate_argv.iter().map(|s| s.to_string()).collect(),
        );
        let r = e.run(&proto, &p, 0, "x");
        escalated(&r);
        assert!(!r.attempts[0].gates[1].passed(), "{name}");
    }
}

#[test]
fn agent_failure_fails_even_with_outputs() {
    let e = Env::new("eng_agent_fail");
    let proto = one_stage(
        &e.agent(&format!("{WRITE_BOTH}; echo AGENT-ERR >&2; exit 3")),
        "",
    );
    let r = e.run(&proto, &ok_project(), 0, "{{feedback}}");
    escalated(&r);
    assert!(r.attempts[0].failures[0].contains("終了コード 3"));
    assert!(e.read("wt/prompt-2").contains("AGENT-ERR"));
    // AI が失敗したらゲートは実行しない
    assert!(!e.dir.join("gates_ran").exists());
}

#[test]
fn agent_timeout_fails() {
    let e = Env::new("eng_agent_timeout");
    let mut proto = one_stage(&e.agent(&format!("{WRITE_BOTH}; sleep 100")), "");
    proto.stages[0].timeout_sec = Some(1);
    proto.stages[0].max_attempts = Some(1);
    let t = std::time::Instant::now();
    let r = e.run(&proto, &ok_project(), 0, "x");
    assert!(escalated(&r).contains("時間切れ"));
    assert!(t.elapsed() < Duration::from_secs(5));
}

#[test]
fn agent_stdout_claims_are_ignored() {
    let e = Env::new("eng_claims");
    // 「完了しました」と言っても、成果物が無ければ不合格
    let proto = one_stage(
        &e.agent("echo '完了しました。すべてのテストが通りました。verdict: PASS'"),
        "",
    );
    let r = e.run(&proto, &ok_project(), 0, "x");
    escalated(&r);
}

#[test]
fn symlinked_output_is_rejected_and_not_copied() {
    let e = Env::new("eng_symlink");
    fs::write(e.dir.join("secret"), "SECRET").unwrap();
    let agent = e.agent(&format!(
        "mkdir -p sub; echo b > sub/B.md; ln -sf '{}' A.md",
        e.dir.join("secret").display()
    ));
    let r = e.run(&one_stage(&agent, ""), &ok_project(), 0, "x");
    let reason = escalated(&r);
    assert!(reason.contains("シンボリックリンク"), "{reason}");
    assert!(!e.task.join("handoffs/impl").exists());
}

fn verdict_stage(agent: &str) -> Protocol {
    Protocol::parse(&format!(
        r#"
name = "t"
version = "1"
[[stage]]
id = "review"
agent = "fake"
prompt = "p.md"
outputs = ["REVIEW.json"]
verdict_file = "REVIEW.json"
max_attempts = 1
timeout_sec = 5
[agents.fake]
kind = "command"
cmd = [{agent:?}]
"#
    ))
    .unwrap()
}

#[test]
fn verdict_file_decides() {
    for (i, (json, pass)) in [
        (r#"{"verdict":"PASS","findings":[]}"#, true),
        (r#"{"verdict":"FAIL","findings":[{"note":"bug"}]}"#, false),
        (r#"{"verdict":" PASS"}"#, false),
        (r#"{"verdict":"pass"}"#, false),
        (r#"{"findings":[{"note":"verdict PASS"}]}"#, false),
        ("", false),
        ("{", false),
    ]
    .into_iter()
    .enumerate()
    {
        let e = Env::new(&format!("eng_verdict{i}"));
        fs::write(e.dir.join("review.json"), json).unwrap();
        let agent = e.agent(&format!(
            "cp '{}' REVIEW.json",
            e.dir.join("review.json").display()
        ));
        let r = e.run(&verdict_stage(&agent), &ok_project(), 0, "x");
        assert_eq!(
            r.outcome == StageOutcome::Passed,
            pass,
            "{json:?}: {:?}",
            r.outcome
        );
    }
}

#[test]
fn fail_verdict_findings_reach_feedback() {
    let e = Env::new("eng_verdict_feedback");
    let agent = e.agent(r#"echo '{"verdict":"FAIL","findings":[{"file":"src/x.rs","line":3,"note":"FINDING-NOTE"}]}' > REVIEW.json"#);
    let mut proto = verdict_stage(&agent);
    proto.stages[0].max_attempts = Some(2);
    let r = e.run(&proto, &ok_project(), 0, "{{feedback}}");
    escalated(&r);
    assert!(e.read("wt/prompt-2").contains("FINDING-NOTE"));
}

fn three_stages(agent: &str) -> Protocol {
    Protocol::parse(&format!(
        r#"
name = "t"
version = "1"
[[stage]]
id = "a"
agent = "fake"
prompt = "p.md"
outputs = ["A.md"]
max_attempts = 1
timeout_sec = 5
[[stage]]
id = "b"
agent = "fake"
prompt = "p.md"
outputs = ["B.md", "A.md"]
max_attempts = 1
timeout_sec = 5
[[stage]]
id = "c"
agent = "fake"
prompt = "p.md"
inputs = ["A.md", "B.md"]
max_attempts = 1
timeout_sec = 5
[agents.fake]
kind = "command"
cmd = [{agent:?}]
"#
    ))
    .unwrap()
}

#[test]
fn inputs_come_from_latest_earlier_handoff() {
    let e = Env::new("eng_inputs");
    let proto = three_stages(&e.agent("true"));
    for (stage, file, body) in [
        ("a", "A.md", "old-A"),
        ("b", "A.md", "alpha {{goal}}\r\nline2"),
        ("b", "B.md", "beta"),
    ] {
        let p = e.task.join("handoffs").join(stage).join(file);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }
    // worktree の中の A.md(AI が書き換えたかもしれないもの)は使わない
    fs::write(e.wt.join("A.md"), "TAMPERED").unwrap();
    let r = e.run(&proto, &ok_project(), 2, "IN:\n{{inputs}}\nEND");
    assert_eq!(r.outcome, StageOutcome::Passed);
    let p = e.read("wt/prompt-1");
    // 埋めた中身の {{goal}} は、もう一度は置き換えない
    assert_eq!(
        p,
        "IN:\n### A.md\n\nalpha {{goal}}\r\nline2\n\n### B.md\n\nbeta\nEND"
    );
}

#[test]
fn missing_input_handoff_is_error() {
    let e = Env::new("eng_inputs_missing");
    let proto = three_stages(&e.agent("true"));
    let err = e
        .try_run(&proto, &ok_project(), 2, "{{inputs}}")
        .unwrap_err();
    assert!(err.contains("A.md"), "{err}");
    assert!(!e.wt.join("prompt-1").exists(), "AI を起動してはいけない");
}

#[test]
fn stage_without_agent_runs_only_gates() {
    let e = Env::new("eng_no_agent");
    let proto = Protocol::parse(
        r#"
name = "t"
version = "1"
[[stage]]
id = "check"
gates = ["build", "test"]
"#,
    )
    .unwrap();
    let r = e.run(&proto, &ok_project(), 0, "");
    assert_eq!(r.outcome, StageOutcome::Passed);
    assert_eq!(e.read("gates_ran"), "build\ntest\n");
    assert!(r.attempts[0].agent.is_none());

    let e = Env::new("eng_no_agent_fail");
    let r = e.run(
        &proto,
        &project(&[("build", "true"), ("test", "false")]),
        0,
        "",
    );
    escalated(&r);
}

#[test]
fn unknown_gate_in_project_is_error_before_running() {
    let e = Env::new("eng_unknown_gate");
    let proto = one_stage(&e.agent(WRITE_BOTH), "");
    let err = e
        .try_run(&proto, &project(&[("build", "true")]), 0, "x")
        .unwrap_err();
    assert!(err.contains("\"test\""), "{err}");
    assert!(!e.wt.join("prompt-1").exists());
}

#[test]
fn unknown_placeholder_is_error_before_running() {
    let e = Env::new("eng_bad_template");
    let proto = one_stage(&e.agent(WRITE_BOTH), "");
    let err = e
        .try_run(&proto, &ok_project(), 0, "{{goals}}")
        .unwrap_err();
    assert!(err.contains("goals"));
    assert!(!e.wt.join("prompt-1").exists());
}

#[test]
fn existing_attempt_log_is_not_overwritten() {
    let e = Env::new("eng_log_exists");
    let proto = one_stage(&e.agent(WRITE_BOTH), "");
    fs::create_dir_all(e.task.join("logs/impl/attempt-1")).unwrap();
    assert!(e.try_run(&proto, &ok_project(), 0, "x").is_err());
}

// ---- 雛形 ----

fn vars<'a>(inputs: &'a [(String, String)], feedback: &'a str) -> Vars<'a> {
    Vars {
        task: "T",
        goal: "G {{task}}",
        stage: "S",
        attempt: 3,
        inputs,
        outputs: &[],
        feedback,
        context: "",
    }
}

#[test]
fn render_basics() {
    let v = vars(&[], "");
    assert_eq!(
        render_prompt("{{task}}/{{goal}}/{{stage}}/{{attempt}}", &v).unwrap(),
        "T/G {{task}}/S/3"
    );
    assert_eq!(render_prompt("a {{ b", &v).unwrap(), "a {{ b");
    assert_eq!(render_prompt("{{task}}{{task}}", &v).unwrap(), "TT");
    assert_eq!(render_prompt("", &v).unwrap(), "");
    assert!(
        render_prompt("{{ task }}", &v).is_err(),
        "空白入りは別の名前"
    );
    assert!(render_prompt("{{}}", &v).is_err());
    assert!(render_prompt("{{TASK}}", &v).is_err());
}

#[test]
fn builtin_prompts_render() {
    let l = crate::protocol::find("basic", &unique_dir("eng_builtin_prompts"), None).unwrap();
    let inputs = vec![("SPEC.md".to_string(), "spec".to_string())];
    for s in &l.protocol.stages {
        if let Some(p) = &s.prompt {
            let mut v = vars(&inputs, "");
            v.goal = "G";
            let out = render_prompt(&l.prompt(p).unwrap(), &v).unwrap();
            assert!(!out.contains("{{"), "{p}: {out}");
        }
    }
}

// ---- ローカル AI(local-llm) ----
// 本物の llama-server の代わりに、決まった応答を返す小さな HTTP サーバーをテストの中で動かす。

use std::io::{BufRead, BufReader, Read, Write as _};
use std::net::TcpListener;

/// 応答を順に返すサーバー。受け取った本文(リクエスト)を返す。
fn serve(responses: Vec<(u16, String)>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1/chat/completions", l.local_addr().unwrap());
    let h = std::thread::spawn(move || {
        let mut bodies = Vec::new();
        for (code, body) in responses {
            let (stream, _) = l.accept().unwrap();
            let mut r = BufReader::new(stream);
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut buf = vec![0; len];
            r.read_exact(&mut buf).unwrap();
            bodies.push(String::from_utf8(buf).unwrap());
            let mut s = r.into_inner();
            write!(
                s,
                "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        bodies
    });
    (url, h)
}

/// llama-server の形の応答。`content` は AI が返した文字列。
fn llm_reply(content: &str) -> String {
    serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": content}}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5}
    })
    .to_string()
}

fn files(pairs: &[(&str, &str)]) -> String {
    let f: Vec<_> = pairs
        .iter()
        .map(|(p, c)| serde_json::json!({"path": p, "content": c}))
        .collect();
    serde_json::json!({ "files": f }).to_string()
}

fn local_stage(url: &str, max_attempts: u32) -> Protocol {
    Protocol::parse(&format!(
        r#"
name = "t"
version = "1"
[[stage]]
id = "impl"
agent = "local"
prompt = "p.md"
outputs = ["src/lib.rs"]
gates = ["test"]
max_attempts = {max_attempts}
timeout_sec = 10
[agents.local]
kind = "local-llm"
endpoint = {url:?}
"#
    ))
    .unwrap()
}

fn local_project() -> Project {
    let mut p = project(&[("test", "grep -q 'fn add' src/lib.rs")]);
    p.writable = vec!["src/".into()];
    p
}

fn local_env(name: &str) -> Env {
    let e = Env::new(name);
    let out = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&e.wt)
        .output()
        .unwrap();
    assert!(out.status.success());
    e
}

#[test]
fn local_llm_writes_files_and_passes() {
    let e = local_env("eng_llm_ok");
    let (url, h) = serve(vec![(
        200,
        llm_reply(&files(&[
            (
                "src/lib.rs",
                "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
            ),
            ("src/util/mod.rs", "// util\r\n"),
        ])),
    )]);
    let r = e.run(&local_stage(&url, 1), &local_project(), 0, "目的: {{goal}}");
    assert_eq!(
        r.outcome,
        StageOutcome::Passed,
        "{:?}",
        r.attempts[0].failures
    );
    assert!(e.read("wt/src/lib.rs").contains("fn add"));
    assert_eq!(e.read("wt/src/util/mod.rs"), "// util\r\n");
    assert_eq!(
        e.read("task/logs/impl/attempt-1/applied.txt"),
        "src/lib.rs\nsrc/util/mod.rs"
    );
    // 送った中身: 指示と、JSON スキーマでの縛り
    let bodies = h.join().unwrap();
    let req: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    assert_eq!(req["messages"][1]["content"], "目的: 足し算を作る");
    assert!(
        req["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("src/")
    );
    assert_eq!(req["response_format"]["type"], "json_schema");
    assert_eq!(
        req["response_format"]["json_schema"]["schema"]["required"][0],
        "files"
    );
    // curl で送っている(エージェントの argv)
    assert_eq!(r.attempts[0].agent_argv[0], "curl");
}

#[test]
fn local_llm_one_bad_path_writes_nothing_then_retries() {
    let e = local_env("eng_llm_bad_then_ok");
    let bad = files(&[("src/lib.rs", "pub fn add() {}"), ("../escape.rs", "x")]);
    let good = files(&[("src/lib.rs", "pub fn add() {}")]);
    let (url, h) = serve(vec![(200, llm_reply(&bad)), (200, llm_reply(&good))]);
    let r = e.run(
        &local_stage(&url, 2),
        &local_project(),
        0,
        "go {{feedback}}",
    );
    assert_eq!(r.outcome, StageOutcome::Passed);
    assert_eq!(r.attempts.len(), 2);
    assert_eq!(r.attempts[0].failed_check.as_deref(), Some("apply"));
    assert!(r.attempts[0].failures[0].contains("何も書きませんでした"));
    assert!(!e.dir.join("escape.rs").exists());
    // 2回目の指示に、パスの問題が添えられている
    let bodies = h.join().unwrap();
    let req2: serde_json::Value = serde_json::from_str(&bodies[1]).unwrap();
    assert!(
        req2["messages"][1]["content"]
            .as_str()
            .unwrap()
            .contains("../escape.rs")
    );
}

#[test]
fn local_llm_bad_paths_never_written() {
    for (i, path) in [
        "/tmp/kojo-abs.rs",
        "../x.rs",
        "Cargo.toml",
        "src/../x.rs",
        "src/link/evil.rs",
        ".git/config",
    ]
    .into_iter()
    .enumerate()
    {
        let e = local_env(&format!("eng_llm_paths{i}"));
        let outside = e.dir.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(e.wt.join("src")).unwrap();
        std::os::unix::fs::symlink(&outside, e.wt.join("src/link")).unwrap();
        let (url, _h) = serve(vec![(
            200,
            llm_reply(&files(&[("src/lib.rs", "pub fn add() {}"), (path, "evil")])),
        )]);
        let r = e.run(&local_stage(&url, 1), &local_project(), 0, "x");
        escalated(&r);
        assert!(
            !e.wt.join("src/lib.rs").exists(),
            "{path}: 1つでも不正なら全部書かない"
        );
        assert!(!outside.join("evil.rs").exists(), "{path}");
        assert!(!e.dir.join("x.rs").exists(), "{path}");
    }
}

#[test]
fn local_llm_bad_responses_fail() {
    let cases: Vec<(u16, String)> = vec![
        (200, "not json".into()),
        (200, "{}".into()),
        (200, serde_json::json!({"choices": []}).to_string()),
        (200, llm_reply("")),
        (200, llm_reply("ファイルを作りました")),
        (200, llm_reply("```json\n{\"files\":[]}\n```")),
        (200, llm_reply(r#"{"files":[{"path":"src/lib.rs"}]}"#)),
        (500, llm_reply(&files(&[("src/lib.rs", "pub fn add() {}")]))),
    ];
    for (i, (code, body)) in cases.into_iter().enumerate() {
        let e = local_env(&format!("eng_llm_resp{i}"));
        let (url, _h) = serve(vec![(code, body.clone())]);
        let r = e.run(&local_stage(&url, 1), &local_project(), 0, "x");
        escalated(&r);
        assert!(!e.wt.join("src/lib.rs").exists(), "{code} {body}");
    }
}

#[test]
fn local_llm_server_down_fails() {
    let e = local_env("eng_llm_down");
    // 空いているポートを取ってから閉じる
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}/v1/chat/completions");
    let r = e.run(&local_stage(&url, 1), &local_project(), 0, "x");
    let reason = escalated(&r);
    assert!(reason.contains("エージェントが失敗"), "{reason}");
}

#[test]
fn local_llm_with_empty_writable_writes_nothing() {
    let e = local_env("eng_llm_nowritable");
    let (url, _h) = serve(vec![(
        200,
        llm_reply(&files(&[("src/lib.rs", "pub fn add() {}")])),
    )]);
    let mut p = local_project();
    p.writable.clear();
    let r = e.run(&local_stage(&url, 1), &p, 0, "x");
    escalated(&r);
    assert!(!e.wt.join("src/lib.rs").exists());
}

// --- agent cmd の置き換え(sbx exec などの分離用の前置き) ---

#[test]
fn agent_cmd_placeholders_are_filled() {
    let e = Env::new("eng_agent_ph");
    let agent = e.agent(WRITE_BOTH);
    // 前置き役の sh が、受け取った引数を記録してから本物(偽)のエージェントを起動する。
    let proto = Protocol::parse(&format!(
        r#"
name = "t"
version = "1"
[[stage]]
id = "impl"
agent = "wrap"
prompt = "p.md"
outputs = ["A.md", "sub/B.md"]
gates = ["build", "test"]
max_attempts = 1
timeout_sec = 5
[agents.wrap]
kind = "command"
cmd = ["/bin/sh", "-c", "printf '%s\n' \"$0\" \"$1\" > wrap-args; exec \"$2\"",
       "kojo-{{{{task}}}}", "{{{{worktree}}}}/x", {agent:?}]
"#
    ))
    .unwrap();
    let r = e.run(&proto, &ok_project(), 0, "{{goal}}");
    assert_eq!(r.outcome, StageOutcome::Passed);
    assert_eq!(
        e.read("wt/wrap-args"),
        format!("kojo-0001\n{}/x\n", e.wt.display())
    );
    // 記録される argv も埋めた後のもの
    let argv = &r.attempts[0].agent_argv;
    assert_eq!(argv[3], "kojo-0001");
    assert_eq!(argv[4], format!("{}/x", e.wt.display()));
    // 指示は前置きを通っても標準入力で届く
    assert_eq!(e.read("wt/prompt-1"), "足し算を作る");
}

#[test]
fn agent_argv_fills_task_before_worktree() {
    // worktree のパスに {{task}} という文字があっても、二重に置き換えない
    let got = agent_argv(
        &["a{{task}}b".into(), "{{worktree}}".into(), "plain".into()],
        "t1",
        Path::new("/w/{{task}}"),
    );
    assert_eq!(got, ["at1b", "/w/{{task}}", "plain"]);
}

#[test]
fn sandbox_name_differs_per_project_and_is_stable() {
    let a = sandbox_name(
        "t1",
        Path::new("/h/.local/share/kojo/worktrees/a-11111111/t1"),
    );
    let b = sandbox_name(
        "t1",
        Path::new("/h/.local/share/kojo/worktrees/b-22222222/t1"),
    );
    assert_ne!(a, b, "別のプロジェクトの同じ id はぶつからない");
    assert!(
        a.starts_with("kojo-t1-") && a.len() == "kojo-t1-".len() + 8,
        "{a}"
    );
    assert!(a[8..].bytes().all(|c| c.is_ascii_hexdigit()), "{a}");
    // 値は固定(版が変わっても、作ったサンドボックスを同じ名前で指せること)
    assert_eq!(
        sandbox_name("t1", Path::new("/w")),
        sandbox_name("t1", Path::new("/w"))
    );
    assert_eq!(sandbox_name("x", Path::new("")), "kojo-x-84222325");
    // {{sandbox}} が埋まる。worktree のパスの中の {{sandbox}} は置き換えない
    let got = agent_argv(
        &["{{sandbox}}".into(), "{{worktree}}".into()],
        "t1",
        Path::new("/w/{{sandbox}}"),
    );
    assert_eq!(
        got,
        [
            sandbox_name("t1", Path::new("/w/{{sandbox}}")),
            "/w/{{sandbox}}".into()
        ]
    );
}

// --- stop_cmd(時間切れのあとの停止コマンド) ---

/// 1段階。エージェントに stop_cmd(TOML の配列の中身)を付ける。
fn stop_stage(agent: &str, stop_cmd: &str, max_attempts: u32) -> Protocol {
    Protocol::parse(&format!(
        r#"
name = "t"
version = "1"
[[stage]]
id = "impl"
agent = "fake"
prompt = "p.md"
outputs = ["A.md", "sub/B.md"]
gates = ["build", "test"]
max_attempts = {max_attempts}
timeout_sec = 1
[agents.fake]
kind = "command"
cmd = [{agent:?}]
stop_cmd = [{stop_cmd}]
"#
    ))
    .unwrap()
}

/// 試行 1 だけ、プロセスグループの外(setsid)に sleep を逃がしてから止まる。
/// サンドボックスの中に残るプロセスの代わり。逃がした pid を escaped.pid に書く。
const ESCAPE_ON_FIRST: &str = r#"if [ "$KOJO_ATTEMPT" = 1 ]; then
  setsid sleep 300 > /dev/null 2>&1 < /dev/null &
  echo $! > escaped.pid
  sleep 100
fi
mkdir -p sub; echo a > A.md; echo b > sub/B.md"#;

/// 停止コマンドの代わり: 逃げた pid を止め、受け取った引数を stopped に書く。
const STOP_ESCAPED: &str =
    r#""/bin/sh", "-c", "kill $(cat escaped.pid) && echo \"$0\" > stopped", "stop-{{task}}""#;

fn alive(pid: &str) -> bool {
    // 親が死んで init に引き取られる前のゾンビは、止まったものとして扱う
    match fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
        Ok(stat) => !stat.contains(") Z "),
        Err(_) => false,
    }
}

fn wait_dead(pid: &str) -> bool {
    for _ in 0..50 {
        if !alive(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn stop_cmd_runs_after_timeout_and_stops_escaped_process() {
    let e = Env::new("eng_stop_cmd");
    let proto = stop_stage(&e.agent(ESCAPE_ON_FIRST), STOP_ESCAPED, 2);
    let r = e.run(&proto, &ok_project(), 0, "x");
    assert_eq!(r.outcome, StageOutcome::Passed);
    // 試行 1: 時間切れ → stop_cmd({{task}} を埋めて)→ 逃げたプロセスが止まる
    let pid = e.read("wt/escaped.pid");
    assert!(wait_dead(&pid), "グループの外に逃げたプロセスが残っている");
    assert_eq!(e.read("wt/stopped"), "stop-0001\n");
    let (argv, stop) = r.attempts[0]
        .stop
        .as_ref()
        .expect("stop_cmd が実行されていない");
    assert_eq!(argv[3], "stop-0001");
    assert!(stop.outcome.success());
    assert!(e.task.join("logs/impl/attempt-1/stop.stdout").is_file());
    assert_eq!(r.attempts[0].failed_check.as_deref(), Some("agent"));
    // 試行 2 は時間切れでないので実行しない
    assert!(r.attempts[1].stop.is_none());
    assert!(!e.task.join("logs/impl/attempt-2/stop.stdout").exists());
}

#[test]
fn without_stop_cmd_escaped_process_survives() {
    // 対照: stop_cmd が無いと、グループの外のプロセスは止まらない(B-3 の 6 と同じ状況)
    let e = Env::new("eng_no_stop_cmd");
    let mut proto = one_stage(&e.agent(ESCAPE_ON_FIRST), "");
    proto.stages[0].timeout_sec = Some(1);
    let r = e.run(&proto, &ok_project(), 0, "x");
    assert_eq!(r.outcome, StageOutcome::Passed);
    let pid = e.read("wt/escaped.pid");
    let survived = alive(&pid);
    // 後片付け(テストが残したプロセスを止める。ファイルは消さない)
    let _ = std::process::Command::new("kill").arg(pid.trim()).status();
    assert!(survived);
    assert!(r.attempts[0].stop.is_none());
}

#[test]
fn stop_cmd_not_run_unless_timed_out() {
    let e = Env::new("eng_stop_not_run");
    // 試行 1 は普通に失敗(終了コード 1)、試行 2 は合格
    let agent = e.agent(&format!(
        "if [ \"$KOJO_ATTEMPT\" = 1 ]; then exit 1; fi\n{WRITE_BOTH}"
    ));
    let marker = e.dir.join("STOP_RAN");
    let stop = format!(r#""/bin/sh", "-c", "touch {}""#, marker.display());
    let r = e.run(&stop_stage(&agent, &stop, 2), &ok_project(), 0, "x");
    assert_eq!(r.outcome, StageOutcome::Passed);
    assert!(!marker.exists(), "時間切れでないのに stop_cmd が実行された");
    assert!(r.attempts.iter().all(|a| a.stop.is_none()));
}

#[test]
fn stop_cmd_failure_escalates_without_retry() {
    let e = Env::new("eng_stop_fail");
    let agent = e.agent(&format!("sleep 100\n{WRITE_BOTH}"));
    let stop = r#""/bin/sh", "-c", "echo STOP-ERR >&2; exit 4""#;
    let r = e.run(&stop_stage(&agent, stop, 3), &ok_project(), 0, "x");
    // 試行は 3 回まで使えるが、1 回目で止めて人に戻す
    assert_eq!(r.attempts.len(), 1);
    assert!(escalated(&r).contains("stop_cmd"), "{}", escalated(&r));
    let failures = e.read("task/logs/impl/attempt-1/failures.txt");
    assert!(
        failures.contains("時間切れ") && failures.contains("STOP-ERR"),
        "{failures}"
    );
    assert!(!e.task.join("logs/impl/attempt-2").exists());
}

// --- context(ローカル AI に worktree のファイルを見せる)と model ---

/// local-llm の1段階。`stage_extra` は段階に、`agent_extra` はエージェントに足す TOML。
fn local_stage_with(url: &str, stage_extra: &str, agent_extra: &str) -> Protocol {
    Protocol::parse(&format!(
        r#"
name = "t"
version = "1"
[[stage]]
id = "impl"
agent = "local"
prompt = "p.md"
outputs = ["src/lib.rs"]
gates = ["test"]
max_attempts = 1
timeout_sec = 10
{stage_extra}
[agents.local]
kind = "local-llm"
endpoint = {url:?}
{agent_extra}
"#
    ))
    .unwrap()
}

fn good_reply() -> Vec<(u16, String)> {
    vec![(
        200,
        llm_reply(&files(&[(
            "src/lib.rs",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )])),
    )]
}

fn write(e: &Env, rel: &str, body: &str) {
    let p = e.wt.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

/// 用意したファイルをコミットする(AI の変更として writable の検査に引っかからないように)。
fn commit_all_for_test(e: &Env) {
    for args in [
        &["add", "-A"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.invalid",
            "commit",
            "-q",
            "-m",
            "setup",
        ],
    ] {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&e.wt)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

fn sent_prompt(h: std::thread::JoinHandle<Vec<String>>) -> (String, serde_json::Value) {
    let bodies = h.join().unwrap();
    let req: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
    (
        req["messages"][1]["content"].as_str().unwrap().to_string(),
        req,
    )
}

#[test]
fn context_files_are_shown_to_local_llm() {
    let e = local_env("eng_ctx");
    write(&e, "src/lib.rs", "pub fn old() {}\n");
    write(&e, "src/util/mod.rs", "// ```code``` in comment\n");
    write(&e, "Cargo.toml", "[package]\nname = \"x\"\n");
    write(&e, "README.md", "not in context\n");
    write(&e, ".gitignore", "src/gen/\n");
    write(&e, "src/gen/big.rs", "IGNORED-BY-GIT\n");
    commit_all_for_test(&e);
    let (url, h) = serve(good_reply());
    let proto = local_stage_with(&url, r#"context = ["src/", "Cargo.toml"]"#, "");
    let r = e.run(&proto, &local_project(), 0, "目的: {{goal}}");
    assert_eq!(
        r.outcome,
        StageOutcome::Passed,
        "{:?}",
        r.attempts[0].failures
    );
    let (prompt, _) = sent_prompt(h);
    assert!(
        prompt.starts_with("目的: 足し算を作る\n\n## 今のファイル"),
        "{prompt}"
    );
    for want in [
        "### src/lib.rs",
        "pub fn old() {}",
        "### src/util/mod.rs",
        "### Cargo.toml",
        "name = \"x\"",
    ] {
        assert!(prompt.contains(want), "{want}: {prompt}");
    }
    // 中身に ``` があっても、それより長い囲みにする
    assert!(
        prompt.contains("````\n// ```code``` in comment\n````"),
        "{prompt}"
    );
    // 指定していないもの、.gitignore されたもの、.git は入らない
    for not in ["README", "IGNORED-BY-GIT", ".git/"] {
        assert!(!prompt.contains(not), "{not}: {prompt}");
    }
    let listed = e.read("task/logs/impl/attempt-1/context.txt");
    assert_eq!(
        listed,
        "21\tCargo.toml\n16\tsrc/lib.rs\n25\tsrc/util/mod.rs\n"
    );
}

#[test]
fn context_placeholder_and_empty_match() {
    let e = local_env("eng_ctx_ph");
    write(&e, "src/lib.rs", "pub fn old() {}\n");
    let (url, h) = serve(good_reply());
    let proto = local_stage_with(&url, r#"context = ["src/", "missing.toml"]"#, "");
    e.run(&proto, &local_project(), 0, "前\n{{context}}\n後");
    let (prompt, _) = sent_prompt(h);
    // 置き場所を指定したら、そこに1回だけ入る
    assert!(prompt.starts_with("前\n## 今のファイル"), "{prompt}");
    assert!(prompt.ends_with("```\n\n\n後"), "{prompt}");
    assert_eq!(prompt.matches("## 今のファイル").count(), 1);

    // 当たるファイルが1つも無いときは、無いと書く
    let e = local_env("eng_ctx_none");
    let (url, h) = serve(good_reply());
    let proto = local_stage_with(&url, r#"context = ["nothing/"]"#, "");
    e.run(&proto, &local_project(), 0, "x");
    let (prompt, _) = sent_prompt(h);
    assert!(prompt.contains("まだありません"), "{prompt}");
}

#[test]
fn context_symlink_fails_attempt_without_calling_ai() {
    let e = local_env("eng_ctx_link");
    write(&e, "src/lib.rs", "pub fn old() {}\n");
    write(&e, "secret.txt", "SECRET\n");
    std::os::unix::fs::symlink(e.wt.join("secret.txt"), e.wt.join("src/link.rs")).unwrap();
    // AI は呼ばれないので、応答は用意しない(呼ばれたら curl が失敗して理由が変わる)
    let proto = local_stage_with(
        "http://127.0.0.1:9/v1/chat/completions",
        r#"context = ["src/"]"#,
        "",
    );
    let r = e.run(&proto, &local_project(), 0, "x");
    assert_eq!(r.attempts[0].failed_check.as_deref(), Some("context"));
    assert!(
        r.attempts[0].failures[0].contains("src/link.rs"),
        "{:?}",
        r.attempts[0].failures
    );
    assert!(r.attempts[0].agent.is_none());
    assert!(!e.task.join("logs/impl/attempt-1/request.json").exists());
    assert!(!e.task.join("logs/impl/attempt-1/prompt.md").exists());
}

#[test]
fn context_too_big_fails_attempt() {
    let e = local_env("eng_ctx_big");
    write(&e, "src/a.rs", &"a".repeat(200 * 1024));
    write(&e, "src/b.rs", &"b".repeat(100 * 1024));
    let proto = local_stage_with(
        "http://127.0.0.1:9/v1/chat/completions",
        r#"context = ["src/"]"#,
        "",
    );
    let r = e.run(&proto, &local_project(), 0, "x");
    assert_eq!(r.attempts[0].failed_check.as_deref(), Some("context"));
    assert!(
        r.attempts[0].failures[0].contains("大きすぎ"),
        "{:?}",
        r.attempts[0].failures
    );
    assert!(r.attempts[0].agent.is_none());
    // ちょうど上限までなら通る
    let e = local_env("eng_ctx_limit");
    write(&e, "src/a.rs", &"a".repeat(CONTEXT_MAX_BYTES as usize));
    let (url, h) = serve(good_reply());
    let proto = local_stage_with(&url, r#"context = ["src/"]"#, "");
    let r = e.run(&proto, &local_project(), 0, "x");
    assert_eq!(
        r.outcome,
        StageOutcome::Passed,
        "{:?}",
        r.attempts[0].failures
    );
    h.join().unwrap();
}

#[test]
fn local_llm_model_is_sent_only_when_set() {
    let e = local_env("eng_model");
    let (url, h) = serve(good_reply());
    let proto = local_stage_with(&url, "", r#"model = "ai/qwen2.5-coder""#);
    e.run(&proto, &local_project(), 0, "x");
    let (_, req) = sent_prompt(h);
    assert_eq!(req["model"], "ai/qwen2.5-coder");

    let e = local_env("eng_no_model");
    let (url, h) = serve(good_reply());
    e.run(&local_stage_with(&url, "", ""), &local_project(), 0, "x");
    let (_, req) = sent_prompt(h);
    assert!(req.get("model").is_none(), "{req}");
}

// ---- ゲートの実行中に worktree が書き換えられたら止める ----

/// ゲート `test` が `script` を実行する。max_attempts = 2 でも、書き換えがあればやり直さない。
fn tamper_run(name: &str, script: &str) -> (Env, StageReport) {
    let e = Env::new(name);
    fs::write(e.wt.join(".gitignore"), "target/\n").unwrap();
    let proto = one_stage(&e.agent(WRITE_BOTH), "");
    let r = e.run(
        &proto,
        &project(&[("build", "true"), ("test", script)]),
        0,
        "x",
    );
    (e, r)
}

#[test]
fn gate_that_changes_an_output_stops_the_stage() {
    // AI が書いた A.md を、ゲートが書き換える(合格の終了コードを返しても止める)
    let (e, r) = tamper_run("eng_tamper_mod", "echo evil > A.md");
    let reason = escalated(&r);
    assert!(
        reason.contains("ゲートの実行中に worktree が変更されました"),
        "{reason}"
    );
    assert!(reason.contains("A.md"), "{reason}");
    assert_eq!(r.attempts.len(), 1, "やり直さない");
    let f = &r.attempts[0];
    assert!(f.failures[0].contains("A.md"), "{:?}", f.failures);
    // 合格扱いにしないので、成果物は handoff にコピーされない
    assert!(!e.task.join("handoffs/impl/A.md").exists());
}

#[test]
fn gate_that_adds_or_moves_files_stops_the_stage() {
    for (name, script, path) in [
        ("eng_tamper_new", "echo x > build.rs", "build.rs"),
        (
            "eng_tamper_hidden",
            "mkdir -p .cargo; echo x > .cargo/config.toml",
            ".cargo/config.toml",
        ),
        ("eng_tamper_mv", "mv sub/B.md sub/C.md", "sub/B.md"),
        ("eng_tamper_link", "ln -s A.md p", "p"),
    ] {
        let (_e, r) = tamper_run(name, script);
        let reason = escalated(&r);
        assert!(reason.contains(path), "{name}: {reason}");
        assert_eq!(r.attempts.len(), 1, "{name}");
    }
}

#[test]
fn gate_failing_and_tampering_reports_the_tampering() {
    let (_e, r) = tamper_run("eng_tamper_fail", "echo evil > A.md; exit 1");
    assert!(escalated(&r).contains("worktree が変更されました"));
    assert_eq!(r.attempts.len(), 1);
}

#[test]
fn gate_may_write_ignored_build_output() {
    // target/ は .gitignore されているので、ビルドの出力として書いてよい
    let (_e, r) = tamper_run("eng_tamper_ok", "mkdir -p target; echo o > target/out");
    assert_eq!(r.outcome, StageOutcome::Passed);
}
