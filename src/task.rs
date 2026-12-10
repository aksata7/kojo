//! タスクの作成(`kojo new`)と、タスクのディレクトリの読み書き、`kojo status` の表示。
//!
//! `.kojo/tasks/<task-id>/`
//! - `protocol.toml`  タスク作成時の工程のコピー(あとで工程を変えても影響しない)
//! - `protocol-files/<rel>`  工程が参照する雛形のコピー(工程ファイルからの相対パスのまま)
//! - `state.json`     現在の状態
//! - `handoffs/<stage>/`  合格した成果物
//! - `logs/<stage>/attempt-<n>/`  試行ごとの記録
//! - `hooks/setup.*` / `hooks/teardown.*`  setup_cmd / teardown_cmd の出力

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::engine::{self, Vars};
use crate::project::Project;
use crate::protocol::{self, Protocol, check_ident};
use crate::runner::{self, RunResult, Spec};
use crate::state::{StageState, TaskState};
use crate::worktree;

/// setup_cmd の制限時間(サンドボックスを作るのはイメージの取得などで時間がかかることがある)。
pub const SETUP_CMD_TIMEOUT: Duration = Duration::from_secs(600);
/// teardown_cmd の制限時間。
pub const TEARDOWN_CMD_TIMEOUT: Duration = Duration::from_secs(120);

/// 工程の setup_cmd / teardown_cmd のどちらか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    Setup,
    Teardown,
}

impl Hook {
    fn name(self) -> &'static str {
        match self {
            Hook::Setup => "setup",
            Hook::Teardown => "teardown",
        }
    }
}

/// タスクの工程のコピーにある setup_cmd / teardown_cmd を実行する。
/// - 書かれていなければ `Ok(None)`。
/// - 実行したら `Ok(Some(結果))`。成功かどうかは呼び出し側が `outcome` で判断する。
/// - 環境変数はエージェントと同じく絞り、`KOJO_TASK` を足す。作業場所は worktree。
/// - 出力は `hooks/<setup|teardown>.stdout|stderr`、記録帳に `task_setup` / `task_teardown`。
pub fn run_hook(
    task_dir: &Path,
    hook: Hook,
    base_env: &[(String, String)],
    kill_grace: Duration,
) -> Result<Option<RunResult>, String> {
    let proto = load_task_protocol(task_dir)?;
    let (cmd, timeout) = match hook {
        Hook::Setup => (&proto.setup_cmd, SETUP_CMD_TIMEOUT),
        Hook::Teardown => (&proto.teardown_cmd, TEARDOWN_CMD_TIMEOUT),
    };
    let Some(cmd) = cmd else {
        return Ok(None);
    };
    let state = TaskState::load(&task_dir.join("state.json"))?;
    let argv = engine::agent_argv(cmd, &state.task_id, &state.worktree);
    let mut env: Vec<(String, String)> = base_env
        .iter()
        .filter(|(k, _)| engine::AGENT_ENV_ALLOW.contains(&k.as_str()))
        .cloned()
        .collect();
    env.push(("KOJO_TASK".into(), state.task_id.clone()));
    let name = hook.name();
    let logs = task_dir.join("hooks");
    fs::create_dir_all(&logs).map_err(|e| format!("{} を作れません: {e}", logs.display()))?;
    let run = runner::run(&Spec {
        argv: argv.clone(),
        cwd: state.worktree.clone(),
        env: Some(env),
        stdin: None,
        stdout: logs.join(format!("{name}.stdout")),
        stderr: logs.join(format!("{name}.stderr")),
        timeout,
        pid_file: None,
        kill_grace,
    })?;
    let mut f = serde_json::json!({
        "cmd": argv,
        "duration_ms": run.duration_ms,
        "stdout": run.stdout,
        "stderr": run.stderr,
        "env_names": run.env_names,
        "ok": run.outcome.success(),
    });
    engine::outcome_fields(&mut f, &run.outcome);
    crate::ledger::append(task_dir, &state.task_id, None, &format!("task_{name}"), f)?;
    Ok(Some(run))
}

/// 工程に setup_cmd があるタスクで、準備(setup_cmd)が成功したか。記録帳の最後の `task_setup` を見る。
/// setup_cmd が無い工程なら常に true。
pub fn setup_ready(task_dir: &Path) -> Result<bool, String> {
    if load_task_protocol(task_dir)?.setup_cmd.is_none() {
        return Ok(true);
    }
    let text = match fs::read_to_string(crate::ledger::path(task_dir)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("記録帳を読めません: {e}")),
    };
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .rfind(|v| v["event"] == "task_setup")
        .is_some_and(|v| v["ok"] == true))
}

/// `run_hook` の結果を、失敗ならエラーの文にする。
pub fn hook_result(hook: Hook, r: Option<RunResult>) -> Result<(), String> {
    match r {
        Some(run) if !run.outcome.success() => {
            let tail = fs::read(&run.stderr)
                .map(|b| {
                    let s = String::from_utf8_lossy(&b).into_owned();
                    let lines: Vec<&str> = s.lines().collect();
                    lines[lines.len().saturating_sub(5)..].join("\n")
                })
                .unwrap_or_default();
            Err(format!(
                "{}_cmd が失敗しました({})。出力: {}\n{tail}",
                hook.name(),
                crate::gate::describe(&run.outcome),
                run.stderr.display()
            ))
        }
        _ => Ok(()),
    }
}

pub fn tasks_dir(repo_root: &Path) -> PathBuf {
    repo_root.join(".kojo").join("tasks")
}

/// タスクのディレクトリ(`<repo>/.kojo/tasks/<task-id>`)から、リポジトリのルートを求める。
pub fn repo_root_of(task_dir: &Path) -> Result<PathBuf, String> {
    let root = task_dir
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .filter(|r| task_dir.parent() == Some(tasks_dir(r).as_path()))
        .ok_or_else(|| {
            format!(
                "{} は .kojo/tasks/<task-id> の形ではありません",
                task_dir.display()
            )
        })?;
    Ok(root.to_path_buf())
}

pub fn task_dir(repo_root: &Path, task_id: &str) -> Result<PathBuf, String> {
    check_ident(task_id).map_err(|e| format!("task-id {task_id:?}: {e}"))?;
    Ok(tasks_dir(repo_root).join(task_id))
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn load_task_protocol(task_dir: &Path) -> Result<Protocol, String> {
    let path = task_dir.join("protocol.toml");
    let text =
        fs::read_to_string(&path).map_err(|e| format!("{} を読めません: {e}", path.display()))?;
    Protocol::parse(&text).map_err(|e| format!("{}:\n{e}", path.display()))
}

pub fn read_task_prompt(task_dir: &Path, rel: &str) -> Result<String, String> {
    protocol::check_rel_path(rel)?;
    let path = task_dir.join("protocol-files").join(rel);
    fs::read_to_string(&path).map_err(|e| format!("雛形 {} を読めません: {e}", path.display()))
}

/// `kojo new`。すべて検証してから worktree とタスクのディレクトリを作る。
pub fn new_task(
    repo_root: &Path,
    home: Option<&Path>,
    task_id: &str,
    protocol_name: &str,
    goal: &str,
) -> Result<TaskState, String> {
    let dir = task_dir(repo_root, task_id)?;
    if !repo_root.join(".kojo").is_dir() {
        return Err("`.kojo/` がありません。先に `kojo init` を実行してください".into());
    }
    if dir.exists() {
        return Err(format!("タスク {task_id:?} は既にあります"));
    }
    let home = home.ok_or("HOME が設定されていません(worktree の置き場所を決められません)")?;
    let project = Project::load(repo_root)?;
    let loaded = protocol::find(protocol_name, repo_root, Some(home))?;
    let proto = &loaded.protocol;
    proto.check_gates(&project)?;

    // 雛形を読み、置き換えの名前が正しいか確かめる
    let mut prompts: Vec<(String, String)> = Vec::new();
    for s in &proto.stages {
        if let Some(rel) = &s.prompt {
            let text = loaded.prompt(rel)?;
            engine::render_prompt(
                &text,
                &Vars {
                    task: task_id,
                    goal,
                    stage: &s.id,
                    attempt: 1,
                    inputs: &[],
                    outputs: &s.outputs,
                    feedback: "",
                    context: "",
                },
            )
            .map_err(|e| format!("段階 {:?} の雛形 {rel:?}: {e}", s.id))?;
            if !prompts.iter().any(|(r, _)| r == rel) {
                prompts.push((rel.clone(), text));
            }
        }
    }

    let (wt, branch, base) = worktree::create(repo_root, home, task_id)?;

    fs::create_dir_all(tasks_dir(repo_root))
        .map_err(|e| format!("{} を作れません: {e}", tasks_dir(repo_root).display()))?;
    fs::create_dir(&dir).map_err(|e| format!("{} を作れません: {e}", dir.display()))?;
    write_new(&dir.join("protocol.toml"), loaded.text.as_bytes())?;
    for (rel, text) in &prompts {
        write_new(&dir.join("protocol-files").join(rel), text.as_bytes())?;
    }
    let hash = worktree::hash_file(&dir.join("protocol.toml"))?;
    let ids: Vec<String> = proto.stages.iter().map(|s| s.id.clone()).collect();
    let mut state = TaskState::new(
        task_id,
        goal,
        &proto.name,
        &proto.version,
        &hash,
        wt,
        &branch,
        now_ms(),
        &ids,
    );
    state.base_commit = Some(base.clone());
    state.save(&dir.join("state.json"))?;
    let source = match &loaded.source {
        protocol::Source::Repo(p) | protocol::Source::User(p) => p.display().to_string(),
        protocol::Source::Builtin => "(組み込み)".into(),
    };
    crate::ledger::append(
        &dir,
        task_id,
        None,
        "task_created",
        serde_json::json!({
            "goal": goal,
            "protocol": proto.name,
            "protocol_version": proto.version,
            "protocol_hash": hash,
            "protocol_source": source,
            "worktree": state.worktree,
            "branch": state.branch,
            "base_commit": base,
        }),
    )?;
    Ok(state)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).map_err(|e| format!("{} を作れません: {e}", p.display()))?;
    }
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("{} を作れません: {e}", path.display()))?;
    f.write_all(bytes)
        .map_err(|e| format!("{} に書けません: {e}", path.display()))
}

/// タスクの一覧(名前順)。state.json の無いディレクトリも「壊れている」として返す。
/// タスク ID と、読み込んだ状態(または読めなかった理由)。
pub type TaskEntry = (String, Result<TaskState, String>);

pub fn list(repo_root: &Path) -> Result<Vec<TaskEntry>, String> {
    let dir = tasks_dir(repo_root);
    let mut out = Vec::new();
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(format!("{} を読めません: {e}", dir.display())),
    };
    for e in entries.flatten() {
        if e.path().is_dir() {
            let id = e.file_name().to_string_lossy().into_owned();
            out.push((id, TaskState::load(&e.path().join("state.json"))));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// 一覧の1行: 最初の未完了の段階とその状態。
pub fn summary(state: &TaskState) -> String {
    match state
        .stages()
        .iter()
        .find(|s| s.state() != &StageState::Done)
    {
        None => "完了".into(),
        Some(s) => format!("{}: {}", s.id(), s.state().label()),
    }
}

/// `kojo status <task-id>` の本文。
pub fn detail(repo_root: &Path, task_id: &str) -> Result<String, String> {
    let dir = task_dir(repo_root, task_id)?;
    let state = TaskState::load(&dir.join("state.json"))?;
    let proto = load_task_protocol(&dir)?;
    let mut s = String::new();
    s.push_str(&format!(
        "タスク: {}\n目的: {}\n",
        state.task_id, state.goal
    ));
    s.push_str(&format!(
        "工程: {} {} ({})\n",
        state.protocol_name, state.protocol_version, state.protocol_hash
    ));
    let wt_note = if state.worktree.is_dir() {
        ""
    } else {
        "(見つかりません)"
    };
    s.push_str(&format!(
        "worktree: {}{wt_note}\nブランチ: {}\n\n",
        state.worktree.display(),
        state.branch
    ));
    let approvers = approvers(&dir);
    for (e, st) in state.stages().iter().zip(&proto.stages) {
        s.push_str(&format!("  {:<12} {}", e.id(), e.state().label()));
        // AI のいない段階(人の承認だけ)には試行が無い
        if st.agent.is_some() {
            s.push_str("  ");
            s.push_str(&attempts_text(
                e.state(),
                e.attempts_used(),
                st.max_attempts.unwrap_or(1),
            ));
        }
        if let Some(by) = approved_by(e.state(), approvers.get(e.id())) {
            s.push_str(&format!("  承認: {by}"));
        }
        match e.state() {
            StageState::Escalated { reason } => s.push_str(&format!("\n      理由: {reason}")),
            StageState::Rejected { by, reason } => {
                s.push_str(&format!("\n      却下: {by}: {reason}"))
            }
            StageState::GateFailed { gate, .. } => s.push_str(&format!("\n      不合格: {gate}")),
            StageState::AwaitingApproval => s.push_str(&format!(
                "\n      → kojo approve {} {}",
                state.task_id,
                e.id()
            )),
            _ => {}
        }
        let missing = missing_evidence(&dir, e.id(), e.state(), &st.outputs);
        if !missing.is_empty() {
            s.push_str(&format!("\n      足りない証拠: {}", missing.join(", ")));
        }
        s.push('\n');
    }
    if state
        .stages()
        .iter()
        .all(|e| e.state() == &StageState::Done)
    {
        s.push('\n');
        s.push_str(&merge_hint(&state.branch));
    }
    Ok(s)
}

/// 完了したタスクを取り込む手順(kojo は実行しない。マージするのは人)。
pub fn merge_hint(branch: &str) -> String {
    let b = shell_line(&[branch.to_string()]);
    format!(
        "取り込む手順(元のリポジトリで。kojo はマージしません):\n  \
         git log --oneline HEAD..{b}     # 入るコミット\n  \
         git diff HEAD...{b}             # 中身\n  \
         git merge {b}\n\
         マージしたら、手元でもビルドとテストを(ほかのタスクと合わせた結果は、kojo のゲートを通っていません)。\n\
         片付けは kojo status に出ます\n"
    )
}

/// 試行の回数を言葉にする(「1/2」だと「半分終わった」とも読めるため)。
/// `max` は、不合格ならやり直す上限(max_attempts)。kojo.nvim も同じ規則で表示する。
pub fn attempts_text(state: &StageState, used: u32, max: u32) -> String {
    let what = match state {
        StageState::Pending => return format!("最大 {max} 回"),
        StageState::Running { attempt } => format!("{attempt} 回目を実行中"),
        StageState::GateFailed { attempt, .. } => format!("{attempt} 回目は不合格"),
        StageState::Escalated { .. } => format!("{used} 回試して止まった"),
        StageState::AwaitingApproval
        | StageState::Approved { .. }
        | StageState::Rejected { .. }
        | StageState::Done => format!("{used} 回目で合格"),
    };
    format!("{what}(最大 {max} 回)")
}

/// 記録帳にある、段階ごとの承認者(同じ段階に複数あれば最後のもの)。
/// 承認のあと状態が「完了」に進むと state.json からは承認者が消えるため、記録帳から取る。
/// 記録帳が読めない・壊れた行は飛ばす(表示のためだけに使う)。
fn approvers(task_dir: &Path) -> std::collections::BTreeMap<String, String> {
    let mut m = std::collections::BTreeMap::new();
    let Ok(text) = fs::read_to_string(crate::ledger::path(task_dir)) else {
        return m;
    };
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v["event"] == "approved"
            && let (Some(stage), Some(by)) = (v["stage"].as_str(), v["by"].as_str())
        {
            m.insert(stage.to_string(), by.to_string());
        }
    }
    m
}

/// その段階を承認した人。承認済みなら状態から、完了なら記録帳から。それ以外の状態では無し。
fn approved_by<'a>(state: &'a StageState, from_ledger: Option<&'a String>) -> Option<&'a str> {
    match state {
        StageState::Approved { by } => Some(by),
        StageState::Done => from_ledger.map(String::as_str),
        _ => None,
    }
}

/// 足りない証拠: 合格したはずの段階(完了・承認待ち・承認済み)の成果物が handoff に無いもの。
fn missing_evidence(
    task_dir: &Path,
    stage_id: &str,
    state: &StageState,
    outputs: &[String],
) -> Vec<String> {
    if !matches!(
        state,
        StageState::Done | StageState::AwaitingApproval | StageState::Approved { .. }
    ) {
        return Vec::new();
    }
    let hd = engine::handoff_dir(task_dir, stage_id);
    outputs
        .iter()
        .filter(|o| crate::gate::check_regular_file(&hd, o).is_err())
        .cloned()
        .collect()
}

/// `kojo status --json`(一覧)。画面(kojo.nvim)が読む。
pub fn list_json(repo_root: &Path, home: Option<&Path>) -> Result<serde_json::Value, String> {
    let tasks: Vec<serde_json::Value> = list(repo_root)?
        .into_iter()
        .map(|(id, st)| match st {
            Ok(st) => {
                let awaiting: Vec<&str> = st
                    .stages()
                    .iter()
                    .filter(|s| s.state() == &StageState::AwaitingApproval)
                    .map(|s| s.id())
                    .collect();
                serde_json::json!({"id": id, "summary": summary(&st), "goal": st.goal,
                                   "awaiting_approval": awaiting})
            }
            Err(e) => serde_json::json!({"id": id, "error": e}),
        })
        .collect();
    let stale: Vec<serde_json::Value> = match home {
        Some(h) => stale_worktrees(repo_root, h)?
            .into_iter()
            .map(|s| {
                serde_json::json!({"path": s.path, "reason": s.reason,
                                   "cleanup": s.cleanup.iter().map(|c| shell_line(c)).collect::<Vec<_>>()})
            })
            .collect(),
        None => Vec::new(),
    };
    Ok(serde_json::json!({"repo": repo_root, "tasks": tasks, "stale_worktrees": stale}))
}

/// `kojo status --json <task-id>`。画面(kojo.nvim)が読む。
pub fn detail_json(repo_root: &Path, task_id: &str) -> Result<serde_json::Value, String> {
    let dir = task_dir(repo_root, task_id)?;
    let state = TaskState::load(&dir.join("state.json"))?;
    let proto = load_task_protocol(&dir)?;
    let approvers = approvers(&dir);
    // 記録帳から、段階ごとのトークンの合計と、最後に合格したときのコミット
    let mut usage: std::collections::BTreeMap<String, crate::ledger::Usage> = Default::default();
    let mut commits: std::collections::BTreeMap<String, String> = Default::default();
    if let Ok(text) = fs::read_to_string(crate::ledger::path(&dir)) {
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
                continue;
            };
            let Some(stage) = v["stage"].as_str() else {
                continue;
            };
            match v["event"].as_str() {
                Some("agent_run") => usage
                    .entry(stage.to_string())
                    .or_default()
                    .add_agent_run(&v, &proto),
                Some("stage_passed") => {
                    if let Some(c) = v["commit"].as_str() {
                        commits.insert(stage.to_string(), c.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    let mut total = crate::ledger::Usage::default();
    let mut stages = Vec::new();
    for (idx, (e, st)) in state.stages().iter().zip(&proto.stages).enumerate() {
        let latest = (e.attempts_used() > 0)
            .then(|| engine::stage_log_dir(&dir, e.id(), e.attempts_used()))
            .filter(|p| p.is_dir());
        let mut v = serde_json::json!({
            "id": e.id(),
            "description": st.description,
            "state": e.state(),
            "label": e.state().label(),
            "attempts_used": e.attempts_used(),
            "max_attempts": st.max_attempts,
            "approval": st.approval,
            "approved_by": approved_by(e.state(), approvers.get(e.id())),
            "agent": st.agent,
            "gates": st.gates,
            "outputs": st.outputs,
            "missing_evidence": missing_evidence(&dir, e.id(), e.state(), &st.outputs),
            "handoff_dir": engine::handoff_dir(&dir, e.id()),
            "latest_log_dir": latest,
        });
        if let Some(u) = usage.get(e.id()).filter(|u| !u.is_empty()) {
            v["usage"] = u.to_json();
            total.add(u);
        }
        if let Some(c) = commits.get(e.id()) {
            v["commit"] = serde_json::json!(c);
        }
        // どの AI が担当したか: 種類、サンドボックスの中か、最新の試行で使われたモデル
        if let Some(a) = st.agent.as_ref().and_then(|a| proto.agents.get(a)) {
            match a {
                crate::protocol::Agent::Command { cmd, .. } => {
                    v["agent_kind"] = serde_json::json!("command");
                    v["sandboxed"] = serde_json::json!(cmd.first().is_some_and(|c| c == "sbx"));
                }
                crate::protocol::Agent::LocalLlm { .. } => {
                    v["agent_kind"] = serde_json::json!("local-llm");
                    v["sandboxed"] = serde_json::json!(false);
                }
            }
        }
        if let Some(models) = latest
            .as_ref()
            .and_then(|d| crate::ledger::agent_usage(&d.join("agent.stdout")))
            .and_then(|u| u.get("models").cloned())
        {
            v["models"] = models;
        }
        if e.state() == &StageState::AwaitingApproval {
            // 成果物が足りないときは digest を出さない(承認もできない)
            if let Ok(d) = engine::outputs_digest(&dir, &state, idx, &proto) {
                v["outputs_digest"] = serde_json::json!(d);
            }
        }
        stages.push(v);
    }
    // worktree を git で見るときは、worktree の .git ではなく本体側の管理ディレクトリを使う。
    // .git が差し替えられていたら git_dir を出さない(見る側は git を実行しない)
    let git_dir = repo_root_of(&dir)
        .and_then(|root| worktree::admin_dir(&root, &state.worktree))
        .ok()
        .filter(|g| worktree::check_git_link(&state.worktree, g).is_ok());
    Ok(serde_json::json!({
        "task": state.task_id,
        "goal": state.goal,
        "protocol": {"name": state.protocol_name, "version": state.protocol_version,
                     "hash": state.protocol_hash},
        "worktree": state.worktree,
        "worktree_exists": state.worktree.is_dir(),
        "git_dir": git_dir,
        "branch": state.branch,
        "base_commit": state.base_commit,
        "task_dir": dir,
        "stages": stages,
        "usage": total.to_json(),
    }))
}

/// 不要になった worktree。
#[derive(Debug, Clone)]
pub struct Stale {
    pub path: PathBuf,
    pub reason: String,
    /// 片付けのコマンド(人が実行する)。工程の cleanup_cmds のあとに `git worktree remove`。
    pub cleanup: Vec<Vec<String>>,
}

/// 不要になった worktree の一覧: タスクが無い、完了済み、却下済み、エスカレーションで止まった。
/// 表示するだけで消さない。
pub fn stale_worktrees(repo_root: &Path, home: &Path) -> Result<Vec<Stale>, String> {
    let base = worktree::base_dir(repo_root, home)?;
    let entries = match fs::read_dir(&base) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{} を読めません: {e}", base.display())),
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        if !path.is_dir() {
            continue;
        }
        let id = e.file_name().to_string_lossy().into_owned();
        let dir = task_dir(repo_root, &id).ok();
        let not_ready = dir
            .as_ref()
            .is_some_and(|d| d.join("state.json").is_file() && setup_ready(d) == Ok(false));
        let why = match dir.as_ref().map(|d| TaskState::load(&d.join("state.json"))) {
            None | Some(Err(_)) => Some("対応するタスクがありません"),
            Some(Ok(_)) if not_ready => {
                Some("タスクの準備(setup_cmd)が成功していません(やり直すなら別の id で作り直す)")
            }
            Some(Ok(st)) => {
                let any = |f: fn(&StageState) -> bool| st.stages().iter().any(|s| f(s.state()));
                if st.stages().iter().all(|s| s.state() == &StageState::Done) {
                    Some("タスクは完了しています")
                } else if any(|s| matches!(s, StageState::Rejected { .. })) {
                    Some("タスクは却下されています")
                } else if any(|s| matches!(s, StageState::Escalated { .. })) {
                    Some("タスクはエスカレーションで止まっています(やり直すなら別の id で作り直す)")
                } else {
                    None
                }
            }
        };
        let Some(w) = why else { continue };
        // 工程の片付け(例: サンドボックスを消す)。タスクのコピーが読めなければ省く
        // 準備に失敗したタスクのサンドボックスは、このタスクが作ったものではないかもしれないので出さない
        let mut cleanup: Vec<Vec<String>> = dir
            .as_ref()
            .filter(|_| !not_ready)
            .and_then(|d| load_task_protocol(d).ok())
            .map(|p| {
                p.cleanup_cmds
                    .iter()
                    .map(|c| engine::agent_argv(c, &id, &path))
                    .collect()
            })
            .unwrap_or_default();
        cleanup.push(vec![
            "git".into(),
            "-C".into(),
            repo_root.to_string_lossy().into_owned(),
            "worktree".into(),
            "remove".into(),
            path.to_string_lossy().into_owned(),
        ]);
        out.push(Stale {
            path,
            reason: w.to_string(),
            cleanup,
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// 人がコピーして貼れる1行にする(空白などを含む引数は '...' で囲む)。
pub fn shell_line(argv: &[String]) -> String {
    argv.iter()
        .map(|a| {
            let plain = !a.is_empty()
                && a.chars()
                    // { } , はシェル(fish・bash)の波かっこ展開になるので、含めない
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:=@+%".contains(c));
            if plain {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_line_quotes_only_when_needed() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(shell_line(&v(&["sbx", "rm", "kojo-a1"])), "sbx rm kojo-a1");
        assert_eq!(
            shell_line(&v(&["git", "-C", "/a b/c", "x", "it's", ""])),
            "git -C '/a b/c' x 'it'\\''s' ''"
        );
        assert_eq!(shell_line(&v(&["rm", "/a{b,c}"])), "rm '/a{b,c}'");
    }

    #[test]
    fn attempts_text_by_state() {
        let t = |st: StageState, used, max| attempts_text(&st, used, max);
        assert_eq!(t(StageState::Pending, 0, 3), "最大 3 回");
        assert_eq!(
            t(StageState::Running { attempt: 2 }, 1, 3),
            "2 回目を実行中(最大 3 回)"
        );
        assert_eq!(
            t(
                StageState::GateFailed {
                    attempt: 1,
                    gate: "test".into()
                },
                1,
                3
            ),
            "1 回目は不合格(最大 3 回)"
        );
        assert_eq!(
            t(StageState::Escalated { reason: "x".into() }, 3, 3),
            "3 回試して止まった(最大 3 回)"
        );
        let passed = "1 回目で合格(最大 2 回)";
        assert_eq!(t(StageState::AwaitingApproval, 1, 2), passed);
        assert_eq!(t(StageState::Approved { by: "a".into() }, 1, 2), passed);
        assert_eq!(t(StageState::Done, 1, 2), passed);
        assert_eq!(
            t(
                StageState::Rejected {
                    by: "a".into(),
                    reason: "r".into()
                },
                1,
                2
            ),
            passed
        );
        assert_eq!(t(StageState::Done, 2, 3), "2 回目で合格(最大 3 回)");
    }
}
