//! `kojo bench <bench.toml>`(M9): 課題の一覧を、工程ごとに順に実行して結果を CSV に書き出す。
//!
//! - 承認のある段階を含む工程は使わない(自動承認は作らない。人の待ち時間を測定に混ぜない)。
//! - 課題 × 工程 × repeat 回を、1つずつ順に実行する。各回は普通の kojo のタスク(worktree 付き)。
//! - 完了した回だけ、隠しテスト(AI に見せないテスト)を worktree に入れて実行する。
//! - 結果は1回ごとに results.csv へ追記し(途中で止まってもそこまでは残る)、最後に summary.csv を書く。
//! - 何も消さない(worktree も残る。`kojo status` に不要なものとして出る)。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde::Deserialize;
use serde_json::Value;

use crate::engine::{self, RunStop};
use crate::project::{Project, check_argv};
use crate::protocol::{self, check_rel_path};
use crate::runner::{self, Spec};
use crate::task::Hook;
use crate::{gate, task};

pub const DEFAULT_HIDDEN_TIMEOUT_SEC: u64 = 600;
pub const MAX_REPEAT: u32 = 100;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bench {
    pub name: String,
    #[serde(default = "one")]
    pub repeat: u32,
    pub protocols: Vec<String>,
    pub hidden_timeout_sec: Option<u64>,
    #[serde(rename = "task")]
    pub tasks: Vec<BenchTask>,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenchTask {
    pub id: String,
    pub goal: String,
    #[serde(default)]
    pub hidden_files: Vec<HiddenFile>,
    pub hidden_test: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HiddenFile {
    /// bench.toml のあるディレクトリからの相対パス。
    pub from: String,
    /// worktree からの相対パス。
    pub to: String,
}

/// 名前(bench・課題・工程)は sbx のサンドボックス名にも使えるよう、英数字と `-` だけ。
fn check_name(what: &str, s: &str, errs: &mut Vec<String>) {
    if s.is_empty()
        || !s.starts_with(|c: char| c.is_ascii_alphanumeric())
        || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        errs.push(format!(
            "{what} {s:?}: 英数字と - だけにしてください(先頭は英数字)"
        ));
    }
}

impl Bench {
    pub fn parse(text: &str) -> Result<Bench, String> {
        let b: Bench = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut errs = Vec::new();
        check_name("name", &b.name, &mut errs);
        if b.repeat == 0 || b.repeat > MAX_REPEAT {
            errs.push(format!("repeat は 1 から {MAX_REPEAT} にしてください"));
        }
        if b.hidden_timeout_sec == Some(0) {
            errs.push("hidden_timeout_sec は正の数にしてください".into());
        }
        if b.protocols.is_empty() {
            errs.push("protocols が空です".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for p in &b.protocols {
            check_name("工程", p, &mut errs);
            if !seen.insert(p) {
                errs.push(format!("工程 {p:?} が2回あります"));
            }
        }
        if b.tasks.is_empty() {
            errs.push("task が1つもありません".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for t in &b.tasks {
            check_name("課題 id", &t.id, &mut errs);
            if !seen.insert(&t.id) {
                errs.push(format!("課題 id {:?} が2回あります", t.id));
            }
            if t.goal.trim().is_empty() {
                errs.push(format!("課題 {:?}: goal が空です", t.id));
            }
            check_argv(
                &format!("課題 {:?} の hidden_test", t.id),
                &t.hidden_test,
                &mut errs,
            );
            for h in &t.hidden_files {
                for (k, v) in [("from", &h.from), ("to", &h.to)] {
                    if let Err(e) = check_rel_path(v) {
                        errs.push(format!("課題 {:?} の hidden_files {k} {v:?}: {e}", t.id));
                    }
                }
            }
        }
        // タスク id(<bench>-r<N>-<課題>-<工程>-<回>)が 64 文字に収まるか。N は 4 桁まで見込む。
        let longest_task = b.tasks.iter().map(|t| t.id.len()).max().unwrap_or(0);
        let longest_proto = b.protocols.iter().map(|p| p.len()).max().unwrap_or(0);
        let len = b.name.len()
            + "-r0000-".len()
            + longest_task
            + 1
            + longest_proto
            + 1
            + b.repeat.to_string().len();
        if len > 64 {
            errs.push(format!(
                "名前が長すぎます(タスク id が {len} 文字になります。64 文字まで)。name・課題 id・工程名を短くしてください"
            ));
        }
        if errs.is_empty() {
            Ok(b)
        } else {
            Err(errs.join("\n"))
        }
    }
}

/// 1回分の結果(CSV の1行)。
#[derive(Debug, Clone, Default)]
pub struct Row {
    pub bench: String,
    pub run: String,
    pub task: String,
    pub protocol: String,
    pub rep: u32,
    pub kojo_task: String,
    /// done / escalated / error
    pub outcome: String,
    pub stopped_stage: String,
    pub hidden_pass: bool,
    pub wall_ms: u64,
    pub agent_ms: u64,
    pub gate_ms: u64,
    pub attempts: u64,
    pub escalations: u64,
    pub claude_in_tokens: Option<u64>,
    pub claude_out_tokens: Option<u64>,
    pub claude_cost_usd: Option<f64>,
    pub local_in_tokens: Option<u64>,
    pub local_out_tokens: Option<u64>,
    pub note: String,
}

pub const RESULT_HEADER: &str = "bench,run,task,protocol,rep,kojo_task,outcome,stopped_stage,hidden_pass,\
wall_ms,agent_ms,gate_ms,attempts,escalations,claude_in_tokens,claude_out_tokens,claude_cost_usd,\
local_in_tokens,local_out_tokens,note";

pub const SUMMARY_HEADER: &str = "task,protocol,runs,done,hidden_pass,hidden_pass_rate,\
mean_wall_ms,mean_agent_ms,escalations,mean_claude_in_tokens,mean_claude_out_tokens,\
total_claude_cost_usd,mean_local_in_tokens,mean_local_out_tokens";

/// CSV の1欄。`,` `"` 改行を含むときは `"` で囲み、中の `"` は2つにする。
pub fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map(|x| x.to_string()).unwrap_or_default()
}

impl Row {
    pub fn csv(&self) -> String {
        [
            self.bench.clone(),
            self.run.clone(),
            self.task.clone(),
            self.protocol.clone(),
            self.rep.to_string(),
            self.kojo_task.clone(),
            self.outcome.clone(),
            self.stopped_stage.clone(),
            (self.hidden_pass as u8).to_string(),
            self.wall_ms.to_string(),
            self.agent_ms.to_string(),
            self.gate_ms.to_string(),
            self.attempts.to_string(),
            self.escalations.to_string(),
            opt(self.claude_in_tokens),
            opt(self.claude_out_tokens),
            opt(self.claude_cost_usd),
            opt(self.local_in_tokens),
            opt(self.local_out_tokens),
            self.note.clone(),
        ]
        .iter()
        .map(|f| csv_field(f))
        .collect::<Vec<_>>()
        .join(",")
    }
}

/// タスクの記録帳から、時間・試行・トークンを集計して row に入れる。
/// どのエージェントが command(claude など)か local-llm かは、タスクの工程のコピーで判断する。
pub fn fill_metrics(task_dir: &Path, row: &mut Row) -> Result<(), String> {
    let proto = task::load_task_protocol(task_dir)?;
    let text = fs::read_to_string(crate::ledger::path(task_dir))
        .map_err(|e| format!("記録帳を読めません: {e}"))?;
    let mut first: Option<u64> = None;
    let mut last: Option<u64> = None;
    let mut usage = crate::ledger::Usage::default();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(ts) = v["ts_ms"].as_u64() {
            first = Some(first.map_or(ts, |f| f.min(ts)));
            last = Some(last.map_or(ts, |l| l.max(ts)));
        }
        match v["event"].as_str().unwrap_or("") {
            "attempt_started" => row.attempts += 1,
            "escalated" => row.escalations += 1,
            "gate_result" => row.gate_ms += v["duration_ms"].as_u64().unwrap_or(0),
            "agent_run" => {
                row.agent_ms += v["duration_ms"].as_u64().unwrap_or(0);
                usage.add_agent_run(&v, &proto);
            }
            _ => {}
        }
    }
    if let (Some(f), Some(l)) = (first, last) {
        row.wall_ms = l - f;
    }
    row.claude_in_tokens = usage.claude_in;
    row.claude_out_tokens = usage.claude_out;
    row.claude_cost_usd = usage.claude_cost_usd;
    row.local_in_tokens = usage.local_in;
    row.local_out_tokens = usage.local_out;
    Ok(())
}

/// 隠しファイルを worktree に置く。既にあれば上書きせずエラー。
/// 途中にシンボリックリンクがあれば拒否する(AI が作ったリンク経由で外に書かないため)。
fn place_hidden_files(
    bench_dir: &Path,
    worktree: &Path,
    files: &[HiddenFile],
) -> Result<(), String> {
    for h in files {
        let src = bench_dir.join(&h.from);
        let bytes = fs::read(&src)
            .map_err(|e| format!("隠しファイル {} を読めません: {e}", src.display()))?;
        let dst = crate::apply::check_path(worktree, &h.to, &[".".to_string()])
            .map_err(|e| format!("隠しファイルの置き場所 {e}"))?;
        if let Some(p) = dst.parent() {
            fs::create_dir_all(p).map_err(|e| format!("{} を作れません: {e}", p.display()))?;
        }
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dst)
            .map_err(|e| {
                format!(
                    "隠しファイルを {} に置けません(既にあるなら上書きしません): {e}",
                    h.to
                )
            })?;
        f.write_all(&bytes)
            .map_err(|e| format!("{} に書けません: {e}", dst.display()))?;
    }
    Ok(())
}

/// 事前の検査(1つでも駄目なら何も始めない)。
fn preflight(
    bench: &Bench,
    bench_dir: &Path,
    root: &Path,
    home: Option<&Path>,
    project: &Project,
) -> Result<(), String> {
    let mut errs = Vec::new();
    for name in &bench.protocols {
        match protocol::find(name, root, home) {
            Err(e) => errs.push(e),
            Ok(l) => {
                let appr: Vec<&str> = l
                    .protocol
                    .stages
                    .iter()
                    .filter(|s| s.approval)
                    .map(|s| s.id.as_str())
                    .collect();
                if !appr.is_empty() {
                    errs.push(format!(
                        "工程 {name:?} に承認のある段階があります({})。ベンチには承認の無い工程を使ってください(自動承認はしません)",
                        appr.join(", ")
                    ));
                }
                if let Err(e) = l.protocol.check_gates(project) {
                    errs.push(format!("工程 {name:?}: {e}"));
                }
            }
        }
    }
    for t in &bench.tasks {
        for h in &t.hidden_files {
            let src = bench_dir.join(&h.from);
            match fs::symlink_metadata(&src) {
                Ok(m) if m.is_file() => {}
                _ => {
                    errs.push(format!(
                        "課題 {:?}: 隠しファイル {} がありません(普通のファイルでない)",
                        t.id,
                        src.display()
                    ));
                    continue;
                }
            }
            // git に追跡されていれば worktree に入り、AI に見えてしまう
            let tracked = Command::new("git")
                .arg("-C")
                .arg(root)
                .args(["ls-files", "--error-unmatch", "--"])
                .arg(&src)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            if tracked {
                errs.push(format!(
                    "課題 {:?}: 隠しファイル {} が git に追跡されています。worktree に入って AI に見えるので、.kojo/bench/ などリポジトリの外(git の対象外)に置いてください",
                    t.id,
                    src.display()
                ));
            }
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs.join("\n"))
    }
}

/// 次の実行番号(.kojo/bench-runs/<name>-r<N>)。
fn next_run(runs_dir: &Path, name: &str) -> u32 {
    let prefix = format!("{name}-r");
    let mut max = 0;
    if let Ok(entries) = fs::read_dir(runs_dir) {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if let Some(num) = n.strip_prefix(&prefix).and_then(|r| r.parse::<u32>().ok()) {
                max = max.max(num);
            }
        }
    }
    max + 1
}

fn append_line(path: &Path, line: &str) -> Result<(), String> {
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|e| format!("{} を開けません: {e}", path.display()))?;
    f.write_all(format!("{line}\n").as_bytes())
        .map_err(|e| format!("{} に書けません: {e}", path.display()))
}

fn write_new(path: &Path, text: &str) -> Result<(), String> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("{} を作れません: {e}", path.display()))?;
    f.write_all(text.as_bytes())
        .map_err(|e| format!("{} に書けません: {e}", path.display()))
}

pub struct BenchResult {
    pub run_dir: PathBuf,
    pub rows: Vec<Row>,
}

/// ベンチを最後まで回す。
#[allow(clippy::too_many_arguments)]
pub fn run(
    root: &Path,
    home: Option<&Path>,
    bench_file: &Path,
    project: &Project,
    base_env: &[(String, String)],
    kill_grace: Duration,
    progress: &mut dyn FnMut(&str),
) -> Result<BenchResult, String> {
    let text = fs::read_to_string(bench_file)
        .map_err(|e| format!("{} を読めません: {e}", bench_file.display()))?;
    let bench = Bench::parse(&text).map_err(|e| format!("{}:\n{e}", bench_file.display()))?;
    let bench_dir = bench_file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if !root.join(".kojo").is_dir() {
        return Err(
            "このリポジトリには .kojo/ がありません。先に kojo init を実行してください".into(),
        );
    }
    preflight(&bench, &bench_dir, root, home, project)?;

    let runs_dir = root.join(".kojo/bench-runs");
    fs::create_dir_all(&runs_dir)
        .map_err(|e| format!("{} を作れません: {e}", runs_dir.display()))?;
    let n = next_run(&runs_dir, &bench.name);
    let run_name = format!("{}-r{n}", bench.name);
    let run_dir = runs_dir.join(&run_name);
    fs::create_dir(&run_dir).map_err(|e| format!("{} を作れません: {e}", run_dir.display()))?;
    fs::create_dir(run_dir.join("hidden-logs"))
        .map_err(|e| format!("hidden-logs を作れません: {e}"))?;
    write_new(&run_dir.join("bench.toml"), &text)?;
    let results = run_dir.join("results.csv");
    write_new(&results, &format!("{RESULT_HEADER}\n"))?;

    let total = bench.repeat as usize * bench.tasks.len() * bench.protocols.len();
    let mut rows = Vec::new();
    let timeout = Duration::from_secs(
        bench
            .hidden_timeout_sec
            .unwrap_or(DEFAULT_HIDDEN_TIMEOUT_SEC),
    );
    // 回 → 課題 → 工程 の順(工程を交互に回し、時間帯による差を偏らせない)
    for rep in 1..=bench.repeat {
        for t in &bench.tasks {
            for p in &bench.protocols {
                let kojo_task = format!("{run_name}-{}-{p}-{rep}", t.id);
                progress(&format!(
                    "bench: [{}/{total}] 課題 {} × 工程 {p}({rep} 回目)  タスク {kojo_task}",
                    rows.len() + 1,
                    t.id
                ));
                let mut row = Row {
                    bench: bench.name.clone(),
                    run: run_name.clone(),
                    task: t.id.clone(),
                    protocol: p.clone(),
                    rep,
                    kojo_task: kojo_task.clone(),
                    ..Row::default()
                };
                run_one(
                    root, home, &bench_dir, t, p, &kojo_task, project, base_env, kill_grace,
                    timeout, &run_dir, &mut row, progress,
                );
                append_line(&results, &row.csv())?;
                progress(&format!(
                    "bench:   → {}{}  隠しテスト {}",
                    row.outcome,
                    if row.stopped_stage.is_empty() {
                        String::new()
                    } else {
                        format!("({})", row.stopped_stage)
                    },
                    if row.hidden_pass {
                        "合格"
                    } else {
                        "不合格"
                    }
                ));
                rows.push(row);
            }
        }
    }
    write_new(&run_dir.join("summary.csv"), &summary_csv(&bench, &rows))?;
    Ok(BenchResult { run_dir, rows })
}

#[allow(clippy::too_many_arguments)]
fn run_one(
    root: &Path,
    home: Option<&Path>,
    bench_dir: &Path,
    t: &BenchTask,
    protocol: &str,
    kojo_task: &str,
    project: &Project,
    base_env: &[(String, String)],
    kill_grace: Duration,
    hidden_timeout: Duration,
    run_dir: &Path,
    row: &mut Row,
    progress: &mut dyn FnMut(&str),
) {
    let state = match task::new_task(root, home, kojo_task, protocol, &t.goal) {
        Ok(s) => s,
        Err(e) => {
            row.outcome = "error".into();
            row.note = format!("タスクを作れません: {e}");
            return;
        }
    };
    let task_dir = match task::task_dir(root, kojo_task) {
        Ok(d) => d,
        Err(e) => {
            row.outcome = "error".into();
            row.note = e;
            return;
        }
    };
    // 工程の setup_cmd(例: サンドボックスを作る)。失敗したら AI は動かさない
    let setup = task::run_hook(&task_dir, Hook::Setup, base_env, kill_grace)
        .and_then(|r| task::hook_result(Hook::Setup, r));
    if let Err(e) = setup {
        row.outcome = "error".into();
        row.note = e.lines().next().unwrap_or_default().to_string();
    } else {
        run_and_test(
            bench_dir,
            t,
            &state,
            kojo_task,
            project,
            base_env,
            kill_grace,
            hidden_timeout,
            run_dir,
            &task_dir,
            row,
            progress,
        );
    }
    // 工程の teardown_cmd(例: サンドボックスを止める)。setup が失敗しても実行する
    let teardown = task::run_hook(&task_dir, Hook::Teardown, base_env, kill_grace)
        .and_then(|r| task::hook_result(Hook::Teardown, r));
    if let Err(e) = teardown {
        let first = e.lines().next().unwrap_or_default().to_string();
        row.note = if row.note.is_empty() {
            first
        } else {
            format!("{} / {first}", row.note)
        };
    }
}

#[allow(clippy::too_many_arguments)]
fn run_and_test(
    bench_dir: &Path,
    t: &BenchTask,
    state: &crate::state::TaskState,
    kojo_task: &str,
    project: &Project,
    base_env: &[(String, String)],
    kill_grace: Duration,
    hidden_timeout: Duration,
    run_dir: &Path,
    task_dir: &Path,
    row: &mut Row,
    progress: &mut dyn FnMut(&str),
) {
    let task_dir = task_dir.to_path_buf();
    let stop = engine::run_task(&mut engine::TaskRun {
        task_dir: &task_dir,
        project,
        base_env,
        kill_grace,
        progress,
    });
    match stop {
        Ok(RunStop::AllDone) => row.outcome = "done".into(),
        Ok(RunStop::Escalated { stage, reason }) => {
            row.outcome = "escalated".into();
            row.stopped_stage = stage;
            row.note = reason.lines().next().unwrap_or_default().to_string();
        }
        Ok(RunStop::AwaitingApproval { stage }) | Ok(RunStop::Rejected { stage, .. }) => {
            // 承認の無い工程だけを使うので、ここには来ないはず
            row.outcome = "error".into();
            row.stopped_stage = stage;
            row.note = "承認で止まりました(承認の無い工程を使ってください)".into();
        }
        Err(e) => {
            row.outcome = "error".into();
            row.note = e.lines().next().unwrap_or_default().to_string();
        }
    }
    if let Err(e) = fill_metrics(&task_dir, row) {
        row.note = format!("{} / 集計できません: {e}", row.note);
    }
    if row.outcome != "done" {
        if row.note.is_empty() {
            row.note = "完了しなかったので隠しテストは実行していません".into();
        }
        return;
    }
    // 隠しテスト: AI のコードを動かすので、ゲートと同じく gate_prefix を付ける
    if let Err(e) = place_hidden_files(bench_dir, &state.worktree, &t.hidden_files) {
        row.note = e;
        return;
    }
    let argv = gate::gate_argv(&project.gate_prefix, &t.hidden_test, &state.worktree);
    let logs = run_dir.join("hidden-logs");
    let r = runner::run(&Spec {
        argv,
        cwd: state.worktree.clone(),
        env: None,
        stdin: None,
        stdout: logs.join(format!("{kojo_task}.stdout")),
        stderr: logs.join(format!("{kojo_task}.stderr")),
        timeout: hidden_timeout,
        pid_file: None,
        kill_grace,
    });
    match r {
        Ok(r) => {
            row.hidden_pass = r.outcome.success();
            if !row.hidden_pass {
                row.note = format!("隠しテスト: {}", gate::describe(&r.outcome));
            }
        }
        Err(e) => row.note = format!("隠しテストを実行できません: {e}"),
    }
}

fn mean(vals: &[u64]) -> String {
    if vals.is_empty() {
        String::new()
    } else {
        (vals.iter().sum::<u64>() / vals.len() as u64).to_string()
    }
}

/// 課題 × 工程ごとのまとめ。トークンの平均は、値が取れた回だけで計算する。
pub fn summary_csv(bench: &Bench, rows: &[Row]) -> String {
    let mut out = format!("{SUMMARY_HEADER}\n");
    for t in &bench.tasks {
        for p in &bench.protocols {
            let rs: Vec<&Row> = rows
                .iter()
                .filter(|r| r.task == t.id && &r.protocol == p)
                .collect();
            if rs.is_empty() {
                continue;
            }
            let pass = rs.iter().filter(|r| r.hidden_pass).count();
            let done = rs.iter().filter(|r| r.outcome == "done").count();
            let vals = |f: &dyn Fn(&Row) -> Option<u64>| {
                rs.iter().filter_map(|r| f(r)).collect::<Vec<u64>>()
            };
            let cost: Vec<f64> = rs.iter().filter_map(|r| r.claude_cost_usd).collect();
            let fields = [
                t.id.clone(),
                p.clone(),
                rs.len().to_string(),
                done.to_string(),
                pass.to_string(),
                format!("{:.3}", pass as f64 / rs.len() as f64),
                mean(&vals(&|r| Some(r.wall_ms))),
                mean(&vals(&|r| Some(r.agent_ms))),
                rs.iter().map(|r| r.escalations).sum::<u64>().to_string(),
                mean(&vals(&|r| r.claude_in_tokens)),
                mean(&vals(&|r| r.claude_out_tokens)),
                if cost.is_empty() {
                    String::new()
                } else {
                    format!("{:.4}", cost.iter().sum::<f64>())
                },
                mean(&vals(&|r| r.local_in_tokens)),
                mean(&vals(&|r| r.local_out_tokens)),
            ];
            out.push_str(
                &fields
                    .iter()
                    .map(|f| csv_field(f))
                    .collect::<Vec<_>>()
                    .join(","),
            );
            out.push('\n');
        }
    }
    out
}

/// 人向けのまとめの表(端末に出す)。
pub fn summary_table(bench: &Bench, rows: &[Row]) -> String {
    let mut s = format!(
        "{:<16} {:<20} {:>5} {:>10} {:>12} {:>12}\n",
        "課題", "工程", "回数", "隠しテスト", "平均 wall秒", "平均 AI秒"
    );
    for t in &bench.tasks {
        for p in &bench.protocols {
            let rs: Vec<&Row> = rows
                .iter()
                .filter(|r| r.task == t.id && &r.protocol == p)
                .collect();
            if rs.is_empty() {
                continue;
            }
            let pass = rs.iter().filter(|r| r.hidden_pass).count();
            let wall = rs.iter().map(|r| r.wall_ms).sum::<u64>() as f64 / rs.len() as f64 / 1000.0;
            let agent =
                rs.iter().map(|r| r.agent_ms).sum::<u64>() as f64 / rs.len() as f64 / 1000.0;
            s.push_str(&format!(
                "{:<16} {:<20} {:>5} {:>10} {:>12.1} {:>12.1}\n",
                t.id,
                p,
                rs.len(),
                format!("{pass}/{}", rs.len()),
                wall,
                agent
            ));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const OK: &str = r#"
name = "calc"
repeat = 2
protocols = ["p-a", "p-b"]
[[task]]
id = "add"
goal = "足し算"
hidden_files = [{ from = "h/add.rs", to = "tests/hidden.rs" }]
hidden_test = ["true"]
"#;

    #[test]
    fn parse_ok_and_defaults() {
        let b = Bench::parse(OK).unwrap();
        assert_eq!(b.repeat, 2);
        assert_eq!(b.tasks[0].hidden_files[0].to, "tests/hidden.rs");
        let b = Bench::parse(&OK.replace("repeat = 2\n", "")).unwrap();
        assert_eq!(b.repeat, 1);
        assert!(b.hidden_timeout_sec.is_none());
    }

    #[test]
    fn m9_example_is_valid() {
        let b = Bench::parse(include_str!("../docs/m9/calc.toml")).unwrap();
        assert_eq!(b.protocols, ["bench-claude", "bench-hybrid"]);
        assert_eq!(b.tasks[0].hidden_files[0].from, "hidden/add.rs");
        let s = Bench::parse(include_str!("../docs/m9/calc-sbx.toml")).unwrap();
        assert_eq!(s.protocols, ["bench-sbx-claude", "bench-sbx-hybrid"]);
        assert_eq!(s.repeat, 1);
        assert_eq!(s.tasks, b.tasks, "課題は sbx なしの版と同じ");
    }

    #[test]
    fn parse_errors() {
        let bad = |from: &str, to: &str| Bench::parse(&OK.replace(from, to)).unwrap_err();
        assert!(bad("repeat = 2", "repeat = 0").contains("repeat"));
        assert!(bad("repeat = 2", "repeat = 101").contains("repeat"));
        assert!(bad("name = \"calc\"", "name = \"ca_lc\"").contains("name"));
        assert!(bad("\"p-a\", \"p-b\"", "\"p-a\", \"p-a\"").contains("2回"));
        assert!(bad("\"p-a\", \"p-b\"", "").contains("protocols"));
        assert!(bad("id = \"add\"", "id = \"a.b\"").contains("課題 id"));
        assert!(bad("hidden_test = [\"true\"]", "hidden_test = []").contains("hidden_test"));
        assert!(bad("from = \"h/add.rs\"", "from = \"../x\"").contains("from"));
        assert!(bad("to = \"tests/hidden.rs\"", "to = \"/tmp/x\"").contains("to"));
        assert!(bad("goal = \"足し算\"", "goal = \" \"").contains("goal"));
        assert!(
            bad("name = \"calc\"", &format!("name = \"{}\"", "n".repeat(60))).contains("長すぎ")
        );
        assert!(bad("repeat = 2", "repeat = 2\nbogus = 1").contains("bogus"));
    }

    #[test]
    fn csv_quoting() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv_field("l1\nl2"), "\"l1\nl2\"");
        let r = Row {
            note: "x, \"y\"".into(),
            claude_in_tokens: Some(5),
            ..Row::default()
        };
        let line = r.csv();
        assert!(line.ends_with(",\"x, \"\"y\"\"\""), "{line}");
        // 取れなかった値は空欄(0 と区別する)
        assert!(line.split(',').count() >= 20);
        assert!(line.contains(",5,,,,,"), "{line}");
    }

    #[test]
    fn summary_rates_and_means() {
        let b = Bench::parse(OK).unwrap();
        let row = |p: &str, pass: bool, wall: u64, tin: Option<u64>| Row {
            task: "add".into(),
            protocol: p.into(),
            outcome: if pass { "done" } else { "escalated" }.into(),
            hidden_pass: pass,
            wall_ms: wall,
            claude_in_tokens: tin,
            escalations: (!pass) as u64,
            ..Row::default()
        };
        let rows = vec![
            row("p-a", true, 1000, Some(100)),
            row("p-a", false, 3000, None),
            row("p-b", true, 500, Some(10)),
            row("p-b", true, 700, Some(30)),
        ];
        let s = summary_csv(&b, &rows);
        let lines: Vec<&str> = s.lines().collect();
        assert_eq!(lines[0], SUMMARY_HEADER);
        // p-a: 2回、完了1、合格1、率 0.5、平均 2000ms、エスカレーション 1、トークンは取れた回だけで平均
        assert!(
            lines[1].starts_with("add,p-a,2,1,1,0.500,2000,0,1,100,"),
            "{}",
            lines[1]
        );
        assert!(
            lines[2].starts_with("add,p-b,2,2,2,1.000,600,0,0,20,"),
            "{}",
            lines[2]
        );
        assert!(summary_table(&b, &rows).contains("1/2"));
    }
}
