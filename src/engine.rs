//! 段階を1つ進める処理(§6.2)。
//!
//! 1. 入力ファイルを handoff から取り出し、雛形を埋めて AI を起動する(作業ディレクトリは worktree)。
//! 2. 標準出力・標準エラーをファイルに保存する。時間切れはプロセスグループごと止めて失敗扱い。
//! 3. `outputs` のファイルがすべて存在するか確かめる。判定ファイルがあれば PASS か確かめる。
//! 4. ゲートを順に実行する。終了コードが 0 のときだけ合格。
//! 5. 合格: 成果物を `handoffs/<stage>/` にコピーする。
//! 6. 不合格: `max_attempts` まで、失敗の要点を添えてやり直す。超えたら Escalated。
//!
//! AI の出力(標準出力の文章など)は判定に使わない。見るのは終了コードとファイルだけ。
//! 状態の保存(M4)、承認(M5)、コミットと記録帳(M6)はここではまだ扱わない。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::gate::{self, GateResult, Verdict};
use crate::ledger;
use crate::project::Project;
use crate::protocol::{Agent, Protocol};
use crate::runner::{self, RunResult, Spec};
use crate::state::{StageState, TaskState};
use serde_json::json;

/// エージェントに引き継ぐ環境変数(あれば)。これ以外は `env_clear()` で消す。
pub const AGENT_ENV_ALLOW: &[&str] = &[
    "HOME", "PATH", "LANG", "LC_ALL", "USER", "LOGNAME", "TMPDIR",
];

/// ゲートの制限時間(段階に timeout_sec が無いとき)。
pub const DEFAULT_GATE_TIMEOUT: Duration = Duration::from_secs(3600);

/// 失敗の要点として AI に渡す出力の末尾の長さ(バイト)。
const TAIL_BYTES: usize = 4000;

pub struct StageCtx<'a> {
    pub task_id: &'a str,
    pub goal: &'a str,
    pub protocol: &'a Protocol,
    pub project: &'a Project,
    pub stage_index: usize,
    /// 段階の雛形の中身(agent がある段階では必須)。
    pub prompt_template: Option<&'a str>,
    pub worktree: &'a Path,
    /// worktree の管理ディレクトリ(本体の `.git/worktrees/<名前>`)。worktree の `.git` は
    /// AI が書き換えられるので、git にはこちらを直接渡す([`crate::worktree::admin_dir`])。
    pub git_dir: &'a Path,
    /// `.kojo/tasks/<task-id>/`
    pub task_dir: &'a Path,
    /// エージェントに渡す候補の環境変数(通常は kojo 自身の環境)。
    /// ここから [`AGENT_ENV_ALLOW`] にあるものだけを渡す。
    pub base_env: &'a [(String, String)],
    pub kill_grace: Duration,
}

/// stop_cmd(時間切れのあとの停止コマンド)の制限時間。
pub const STOP_CMD_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
pub struct AttemptReport {
    pub attempt: u32,
    pub log_dir: PathBuf,
    pub agent_argv: Vec<String>,
    pub agent: Option<RunResult>,
    /// 時間切れのあとに実行した stop_cmd(argv と結果)。
    pub stop: Option<(Vec<String>, RunResult)>,
    pub gates: Vec<GateResult>,
    /// 不合格の理由(空なら合格)。
    pub failures: Vec<String>,
    /// 最初に不合格になった確認の名前(agent / outputs / verdict / ゲート名)。
    pub failed_check: Option<String>,
}

/// 試行の境目で呼び出し側(状態の保存)に知らせること。
#[derive(Debug, Clone)]
pub enum AttemptEvent {
    Started {
        attempt: u32,
    },
    AgentFinished {
        attempt: u32,
        argv: Vec<String>,
        run: RunResult,
        /// local-llm に見せた context(ファイル数, 合計バイト数)。
        context: Option<(usize, u64)>,
    },
    /// 時間切れのあとに stop_cmd を実行した。
    StopFinished {
        attempt: u32,
        argv: Vec<String>,
        run: RunResult,
    },
    GateFinished {
        attempt: u32,
        result: GateResult,
    },
    Failed {
        attempt: u32,
        check: String,
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageOutcome {
    Passed,
    Escalated { reason: String },
}

#[derive(Debug, Clone)]
pub struct StageReport {
    pub outcome: StageOutcome,
    pub attempts: Vec<AttemptReport>,
}

pub fn stage_log_dir(task_dir: &Path, stage: &str, attempt: u32) -> PathBuf {
    task_dir
        .join("logs")
        .join(stage)
        .join(format!("attempt-{attempt}"))
}

pub fn handoff_dir(task_dir: &Path, stage: &str) -> PathBuf {
    task_dir.join("handoffs").join(stage)
}

/// 段階を1つ実行する。`Err` は kojo 側の問題(設定の不整合、ファイルを書けない、など)。
/// AI やゲートの失敗は `StageOutcome::Escalated` で返す。
pub fn run_stage(ctx: &StageCtx) -> Result<StageReport, String> {
    run_stage_from(ctx, 1, &mut |_| Ok(()))
}

/// 試行 `first_attempt` から始める(再開用)。試行の数は再開をまたいで `max_attempts` まで。
/// 前の試行の失敗の要点が記録にあれば、それを添える。
pub fn run_stage_from(
    ctx: &StageCtx,
    first_attempt: u32,
    on_event: &mut dyn FnMut(AttemptEvent) -> Result<(), String>,
) -> Result<StageReport, String> {
    let stage = ctx
        .protocol
        .stages
        .get(ctx.stage_index)
        .ok_or_else(|| format!("段階 {} はありません", ctx.stage_index))?;
    let agent = match &stage.agent {
        Some(name) => {
            let a = ctx
                .protocol
                .agents
                .get(name)
                .ok_or_else(|| format!("エージェント {name:?} がありません"))?;
            Some(a.clone())
        }
        None => None,
    };
    if agent.is_some() && ctx.prompt_template.is_none() {
        return Err(format!("段階 {:?} の雛形が渡されていません", stage.id));
    }
    ctx.protocol.check_gates(ctx.project)?;

    let inputs = read_inputs(ctx)?;
    let max_attempts = stage.max_attempts.unwrap_or(1);
    let timeout = stage
        .timeout_sec
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_GATE_TIMEOUT);

    let mut attempts: Vec<AttemptReport> = Vec::new();
    let mut feedback = if first_attempt > 1 {
        let prev = stage_log_dir(ctx.task_dir, &stage.id, first_attempt - 1).join("failures.txt");
        fs::read_to_string(prev).unwrap_or_default()
    } else {
        String::new()
    };
    if first_attempt > max_attempts {
        return Ok(StageReport {
            outcome: StageOutcome::Escalated {
                reason: format!("試行の上限 {max_attempts} 回を使い切っています"),
            },
            attempts,
        });
    }
    for attempt in first_attempt.max(1)..=max_attempts {
        let log_dir = stage_log_dir(ctx.task_dir, &stage.id, attempt);
        if log_dir.exists() {
            return Err(format!(
                "{} が既にあります(記録を上書きしません)",
                log_dir.display()
            ));
        }
        on_event(AttemptEvent::Started { attempt })?;
        fs::create_dir_all(&log_dir)
            .map_err(|e| format!("{} を作れません: {e}", log_dir.display()))?;

        // これ以上やり直さずに、その段階で止めて人に戻す理由
        let mut halt: Option<String> = None;
        let mut report = AttemptReport {
            attempt,
            log_dir: log_dir.clone(),
            agent_argv: Vec::new(),
            agent: None,
            stop: None,
            gates: Vec::new(),
            failures: Vec::new(),
            failed_check: None,
        };

        // 0. local-llm に見せる worktree のファイル(段階の context)
        let context = match &agent {
            Some(_) if !stage.context.is_empty() => {
                collect_context(ctx.worktree, ctx.git_dir, &stage.context).map(Some)
            }
            _ => Ok(None),
        };
        match &context {
            Err(e) => {
                report.failures.push(e.clone());
                report.failed_check = Some("context".into());
            }
            Ok(Some(c)) => {
                let list: String = c.files.iter().map(|(p, n)| format!("{n}\t{p}\n")).collect();
                write_new(&log_dir.join("context.txt"), list.as_bytes())?;
            }
            Ok(None) => {}
        }

        // 1–2. AI を起動する
        if let (Some(agent), Ok(context)) = (&agent, &context) {
            let prompt = render_prompt(
                ctx.prompt_template.unwrap_or_default(),
                &Vars {
                    task: ctx.task_id,
                    goal: ctx.goal,
                    stage: &stage.id,
                    attempt,
                    inputs: &inputs,
                    outputs: &stage.outputs,
                    feedback: &feedback,
                    context: context.as_ref().map(|c| c.text.as_str()).unwrap_or(""),
                },
            )?;
            let prompt_path = log_dir.join("prompt.md");
            write_new(&prompt_path, prompt.as_bytes())?;
            // command: 指示を標準入力で渡す。local-llm: curl で llama-server に送る(§6.5)。
            let (argv, stdin) = match agent {
                Agent::Command { cmd, .. } => (
                    agent_argv(cmd, ctx.task_id, ctx.worktree),
                    Some(prompt_path),
                ),
                Agent::LocalLlm { endpoint, model } => {
                    let req = log_dir.join("request.json");
                    write_new(
                        &req,
                        local_llm_request(&prompt, &ctx.project.writable, model.as_deref())
                            .as_bytes(),
                    )?;
                    (curl_argv(endpoint, &req), None)
                }
            };
            let run = runner::run(&Spec {
                argv: argv.clone(),
                cwd: ctx.worktree.to_path_buf(),
                env: Some(agent_env(ctx, &stage.id, attempt)),
                stdin,
                stdout: log_dir.join("agent.stdout"),
                stderr: log_dir.join("agent.stderr"),
                timeout,
                // kojo が中断されても、再開したときに残った AI を止められるように記録する
                pid_file: Some(log_dir.join("agent.pgid")),
                kill_grace: ctx.kill_grace,
            })?;
            report.agent_argv = argv.clone();
            if !run.outcome.success() {
                report.failures.push(format!(
                    "エージェントが失敗しました({})\n{}",
                    gate::describe(&run.outcome),
                    tail_section("エージェントの標準エラー(末尾)", &run.stderr)
                ));
                report.failed_check = Some("agent".into());
            }
            on_event(AttemptEvent::AgentFinished {
                attempt,
                argv: argv.clone(),
                run: run.clone(),
                context: context
                    .as_ref()
                    .map(|c| (c.files.len(), c.files.iter().map(|(_, n)| n).sum())),
            })?;
            // 時間切れ: プロセスグループは runner が止めた。その外(サンドボックスの中など)に
            // 残ったものは、エージェントの stop_cmd で止める。
            if run.outcome == runner::Outcome::TimedOut
                && let Agent::Command {
                    stop_cmd: Some(sc), ..
                } = agent
            {
                let stop_argv = agent_argv(sc, ctx.task_id, ctx.worktree);
                let stop = runner::run(&Spec {
                    argv: stop_argv.clone(),
                    cwd: ctx.worktree.to_path_buf(),
                    env: Some(agent_env(ctx, &stage.id, attempt)),
                    stdin: None,
                    stdout: log_dir.join("stop.stdout"),
                    stderr: log_dir.join("stop.stderr"),
                    timeout: STOP_CMD_TIMEOUT,
                    pid_file: None,
                    kill_grace: ctx.kill_grace,
                })?;
                if !stop.outcome.success() {
                    report.failures.push(format!(
                        "停止コマンド(stop_cmd)が失敗しました({})。AI が残っているかもしれません\n{}",
                        gate::describe(&stop.outcome),
                        tail_section("停止コマンドの標準エラー(末尾)", &stop.stderr)
                    ));
                    halt = Some(
                        "時間切れのあとの停止コマンド(stop_cmd)が失敗しました。\
                         AI が残っていないか確かめてください"
                            .into(),
                    );
                }
                on_event(AttemptEvent::StopFinished {
                    attempt,
                    argv: stop_argv.clone(),
                    run: stop.clone(),
                })?;
                report.stop = Some((stop_argv, stop));
            }
            // local-llm: 返ってきたファイルを、パスを検査してから書く
            if report.failures.is_empty()
                && let Agent::LocalLlm { .. } = agent
            {
                match apply_local_llm(&run.stdout, ctx.worktree, &ctx.project.writable) {
                    Ok(written) => {
                        write_new(&log_dir.join("applied.txt"), written.join("\n").as_bytes())?;
                    }
                    Err(e) => {
                        report.failures.push(e);
                        report.failed_check = Some("apply".into());
                    }
                }
            }
            report.agent = Some(run);

            // worktree の .git を差し替えられていないか。差し替えられたままだと、人やツールが
            // worktree で git を使ったときに、偽のリポジトリの設定のコマンドが動く
            if let Err(e) = crate::worktree::check_git_link(ctx.worktree, ctx.git_dir) {
                report.failures.push(e.clone());
                report.failed_check = Some("git-tamper".into());
                halt = Some(e);
            }

            // AI が書いてよい場所の外を変えていないか(writable があるときだけ)
            if report.failures.is_empty() && !ctx.project.writable.is_empty() {
                let bad: Vec<String> = crate::worktree::changed_paths(ctx.worktree, ctx.git_dir)?
                    .into_iter()
                    .filter(|p| {
                        !crate::worktree::is_writable(p, &ctx.project.writable)
                            && !stage.outputs.contains(p)
                    })
                    .collect();
                if !bad.is_empty() {
                    report.failures.push(format!(
                        "書いてよい場所(writable: {})の外が変更されています: {}",
                        ctx.project.writable.join(", "),
                        bad.join(", ")
                    ));
                    report.failed_check = Some("writable".into());
                }
            }
        }

        // 3. 成果物と判定ファイル
        if report.failures.is_empty()
            && let Err(errs) = gate::check_outputs(ctx.worktree, &stage.outputs)
        {
            for e in errs {
                report.failures.push(format!("成果物の不足: {e}"));
            }
            report.failed_check = Some("outputs".into());
        }
        if report.failures.is_empty()
            && let Some(vf) = &stage.verdict_file
            && let Err(e) = check_verdict(ctx.worktree, vf)
        {
            report.failures.push(e);
            report.failed_check = Some("verdict".into());
        }

        // 4. ゲート
        if report.failures.is_empty() && !stage.gates.is_empty() {
            // ゲートは AI のコードを実行する(build.rs・テストなど)。その間に worktree が
            // 書き換えられたら、writable の検査をすり抜けてコミットされてしまうので、前後で比べる
            let before = crate::worktree::snapshot(ctx.worktree, ctx.git_dir)?;
            report.gates = gate::run_gates(
                &stage.gates,
                &ctx.project.gates,
                &ctx.project.gate_prefix,
                ctx.worktree,
                &log_dir,
                timeout,
                ctx.kill_grace,
            )?;
            for g in &report.gates {
                on_event(AttemptEvent::GateFinished {
                    attempt,
                    result: g.clone(),
                })?;
            }
            let changed = crate::worktree::snapshot_diff(
                &before,
                &crate::worktree::snapshot(ctx.worktree, ctx.git_dir)?,
            );
            if let Err(e) = crate::worktree::check_git_link(ctx.worktree, ctx.git_dir) {
                report.failures.push(e.clone());
                report.failed_check = Some("git-tamper".into());
                halt = Some(e);
            } else if !changed.is_empty() {
                report.failures.push(format!(
                    "ゲートの実行中に worktree が変更されました: {}",
                    changed.join(", ")
                ));
                report.failed_check = Some("gate-tamper".into());
                halt = Some(format!(
                    "ゲートの実行中に worktree が変更されました({})。\
                     AI の書いたコードがゲートで書き換えた疑いがあります。worktree を確かめてください",
                    changed.join(", ")
                ));
            } else if let Some(g) = report.gates.iter().find(|g| !g.passed()) {
                report.failures.push(format!(
                    "ゲート {} が不合格でした({})\n{}\n{}",
                    g.name,
                    gate::describe(&g.run.outcome),
                    tail_section("標準出力(末尾)", &g.run.stdout),
                    tail_section("標準エラー(末尾)", &g.run.stderr)
                ));
                report.failed_check = Some(g.name.clone());
            }
        }

        // 5. 合格
        if report.failures.is_empty() {
            copy_outputs(ctx, &stage.id, &stage.outputs, &log_dir)?;
            attempts.push(report);
            return Ok(StageReport {
                outcome: StageOutcome::Passed,
                attempts,
            });
        }

        // 6. 不合格
        feedback = format!(
            "## 前回(試行 {attempt})の失敗\n\n{}",
            report.failures.join("\n\n")
        );
        write_new(&log_dir.join("failures.txt"), feedback.as_bytes())?;
        on_event(AttemptEvent::Failed {
            attempt,
            check: report.failed_check.clone().unwrap_or_default(),
            reason: report
                .failures
                .first()
                .and_then(|f| f.lines().next())
                .unwrap_or_default()
                .to_string(),
        })?;
        attempts.push(report);
        // 停止できたか分からないまま次の試行を始めると、残った AI と同じ worktree を
        // 取り合うことになる。そこで止めて人に戻す。
        if let Some(reason) = halt {
            return Ok(StageReport {
                outcome: StageOutcome::Escalated { reason },
                attempts,
            });
        }
    }

    let last = attempts
        .last()
        .map(|a| a.failures.join(" / "))
        .unwrap_or_default();
    let first_line = last.lines().next().unwrap_or_default().to_string();
    Ok(StageReport {
        outcome: StageOutcome::Escalated {
            reason: format!(
                "試行の上限 {max_attempts} 回まで試しても合格しませんでした: {first_line}"
            ),
        },
        attempts,
    })
}

fn check_verdict(worktree: &Path, rel: &str) -> Result<(), String> {
    let path =
        gate::check_regular_file(worktree, rel).map_err(|e| format!("判定ファイルの不足: {e}"))?;
    let bytes = fs::read(&path).map_err(|e| format!("判定ファイル {rel} を読めません: {e}"))?;
    match gate::parse_verdict(&bytes) {
        Ok(Verdict::Pass) => Ok(()),
        Ok(Verdict::Fail { findings }) => {
            let list: Vec<String> = findings.iter().map(|f| f.to_string()).collect();
            Err(format!(
                "判定ファイル {rel} の verdict が FAIL でした\n指摘:\n{}",
                list.join("\n")
            ))
        }
        Err(e) => Err(format!("{rel}: {e}")),
    }
}

/// `inputs` の各ファイルを、それを outputs に持つ直近の前の段階の handoff から読む。
fn read_inputs(ctx: &StageCtx) -> Result<Vec<(String, String)>, String> {
    let stages = &ctx.protocol.stages;
    let stage = &stages[ctx.stage_index];
    let mut out = Vec::new();
    for inp in &stage.inputs {
        let producer = stages[..ctx.stage_index]
            .iter()
            .rev()
            .find(|s| s.outputs.contains(inp))
            .ok_or_else(|| format!("入力 {inp:?} を作る前の段階がありません"))?;
        let dir = handoff_dir(ctx.task_dir, &producer.id);
        let path = gate::check_regular_file(&dir, inp)
            .map_err(|e| format!("段階 {:?} の handoff: {e}", producer.id))?;
        let bytes = fs::read(&path).map_err(|e| format!("{} を読めません: {e}", path.display()))?;
        out.push((inp.clone(), String::from_utf8_lossy(&bytes).into_owned()));
    }
    Ok(out)
}

fn agent_env(ctx: &StageCtx, stage: &str, attempt: u32) -> Vec<(String, String)> {
    agent_env_from(ctx.base_env, ctx.task_id, stage, attempt)
}

fn agent_env_from(
    base_env: &[(String, String)],
    task: &str,
    stage: &str,
    attempt: u32,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = base_env
        .iter()
        .filter(|(k, _)| AGENT_ENV_ALLOW.contains(&k.as_str()))
        .cloned()
        .collect();
    env.push(("KOJO_TASK".into(), task.into()));
    env.push(("KOJO_STAGE".into(), stage.into()));
    env.push(("KOJO_ATTEMPT".into(), attempt.to_string()));
    env
}

/// kojo 自身が試行の途中で中断された(Ctrl+C など)あと、再開する前の片付け。
/// AI とゲートは別のプロセスグループで動くので、kojo が止まっても残っていることがある。
/// 残ったまま次の試行を始めると、同じ worktree を取り合う。
/// 1. その試行で記録したプロセスグループ(`*.pgid`)が残っていれば止める。
/// 2. エージェントに stop_cmd があれば実行する(サンドボックスの中に残ったものは 1 では止まらない)。
///
/// stop_cmd が失敗したら、続けずに人に戻す理由を返す。
fn clean_up_interrupted(
    r: &mut TaskRun,
    state: &TaskState,
    protocol: &Protocol,
    stage_idx: usize,
    attempt: u32,
) -> Result<Option<String>, String> {
    let stage = &protocol.stages[stage_idx];
    let dir = stage_log_dir(r.task_dir, &stage.id, attempt);
    let mut pid_files: Vec<PathBuf> = match fs::read_dir(&dir) {
        Ok(rd) => rd
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "pgid"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("{} を読めません: {e}", dir.display())),
    };
    pid_files.sort();
    let mut stopped = Vec::new();
    for pf in &pid_files {
        if let Some(pgid) = runner::stop_recorded_group(pf, r.kill_grace)? {
            let name = pf.file_stem().map(|n| n.to_string_lossy().into_owned());
            stopped.push(json!({"what": name, "pgid": pgid}));
        }
    }

    let mut fields = json!({"attempt": attempt, "stopped_groups": stopped});
    let mut halt = None;
    let stop_cmd = match stage.agent.as_ref().and_then(|a| protocol.agents.get(a)) {
        Some(Agent::Command {
            stop_cmd: Some(sc), ..
        }) => Some(sc),
        _ => None,
    };
    if let Some(sc) = stop_cmd {
        let argv = agent_argv(sc, &state.task_id, &state.worktree);
        fs::create_dir_all(&dir).map_err(|e| format!("{} を作れません: {e}", dir.display()))?;
        let run = runner::run(&Spec {
            argv: argv.clone(),
            cwd: state.worktree.clone(),
            env: Some(agent_env_from(
                r.base_env,
                &state.task_id,
                &stage.id,
                attempt,
            )),
            stdin: None,
            stdout: dir.join("resume-stop.stdout"),
            stderr: dir.join("resume-stop.stderr"),
            timeout: STOP_CMD_TIMEOUT,
            pid_file: None,
            kill_grace: r.kill_grace,
        })?;
        fields["stop_cmd"] = json!(argv);
        fields["stop_duration_ms"] = json!(run.duration_ms);
        outcome_fields(&mut fields, &run.outcome);
        if !run.outcome.success() {
            halt = Some(format!(
                "中断された試行 {attempt} の残りを止める停止コマンド(stop_cmd)が失敗しました({})。\
                 AI が残っていないか確かめてください。出力: {}",
                gate::describe(&run.outcome),
                run.stderr.display()
            ));
        }
    }
    ledger::append(
        r.task_dir,
        &state.task_id,
        Some(&stage.id),
        "interrupted_cleanup",
        fields,
    )?;
    (r.progress)(&format!(
        "段階 {}: 中断された試行 {attempt} の残りを片付けました(止めたプロセスグループ {} 個{})",
        stage.id,
        stopped.len(),
        if stop_cmd.is_some() {
            if halt.is_some() {
                "、stop_cmd は失敗"
            } else {
                "、stop_cmd を実行"
            }
        } else {
            ""
        }
    ));
    Ok(halt)
}

/// 合格した成果物を、試行の記録(上書きしない)と handoff(最新の合格版)にコピーする。
fn copy_outputs(
    ctx: &StageCtx,
    stage: &str,
    outputs: &[String],
    log_dir: &Path,
) -> Result<(), String> {
    let handoff = handoff_dir(ctx.task_dir, stage);
    for o in outputs {
        let src = gate::check_regular_file(ctx.worktree, o)?;
        let bytes = fs::read(&src).map_err(|e| format!("{} を読めません: {e}", src.display()))?;
        write_new(&log_dir.join("outputs").join(o), &bytes)?;
        let dst = handoff.join(o);
        if let Some(p) = dst.parent() {
            fs::create_dir_all(p).map_err(|e| format!("{} を作れません: {e}", p.display()))?;
        }
        fs::write(&dst, &bytes).map_err(|e| format!("{} に書けません: {e}", dst.display()))?;
    }
    Ok(())
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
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

fn tail_section(title: &str, path: &Path) -> String {
    let bytes = fs::read(path).unwrap_or_default();
    let start = bytes.len().saturating_sub(TAIL_BYTES);
    let text = String::from_utf8_lossy(&bytes[start..]);
    let text = text.trim_end();
    if text.is_empty() {
        format!("--- {title}: (なし) ---")
    } else {
        format!("--- {title} ---\n{text}")
    }
}

// ---- 雛形 ----

pub struct Vars<'a> {
    pub task: &'a str,
    pub goal: &'a str,
    pub stage: &'a str,
    pub attempt: u32,
    pub inputs: &'a [(String, String)],
    pub outputs: &'a [String],
    pub feedback: &'a str,
    /// local-llm に見せる worktree のファイル(段階の context)。無ければ空。
    pub context: &'a str,
}

pub const PLACEHOLDERS: &[&str] = &[
    "task", "goal", "stage", "attempt", "inputs", "outputs", "feedback", "context",
];

/// 雛形を埋める。単純な文字列置換を1回だけ行う(埋めた中身に `{{...}}` があっても、
/// もう一度は置き換えない)。知らない `{{名前}}` はエラー。
/// 2回目以降の試行で雛形に `{{feedback}}` が無ければ、末尾に失敗の要点を足す。
pub fn render_prompt(template: &str, v: &Vars) -> Result<String, String> {
    let inputs = v
        .inputs
        .iter()
        .map(|(name, body)| format!("### {name}\n\n{body}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    let outputs = v.outputs.join(", ");
    let attempt = v.attempt.to_string();

    let mut out = String::with_capacity(template.len() + inputs.len());
    let mut rest = template;
    let mut used_feedback = false;
    let mut used_context = false;
    while let Some(i) = rest.find("{{") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(j) = after.find("}}") else {
            // 閉じていないものは、そのまま残す
            out.push_str(&rest[i..]);
            rest = "";
            break;
        };
        let name = &after[..j];
        let value = match name {
            "task" => v.task,
            "goal" => v.goal,
            "stage" => v.stage,
            "attempt" => &attempt,
            "inputs" => &inputs,
            "outputs" => &outputs,
            "feedback" => {
                used_feedback = true;
                v.feedback
            }
            "context" => {
                used_context = true;
                v.context
            }
            other => {
                return Err(format!(
                    "雛形に知らない置き換え {{{{{other}}}}} があります(使えるもの: {})",
                    PLACEHOLDERS.join(", ")
                ));
            }
        };
        out.push_str(value);
        rest = &after[j + 2..];
    }
    out.push_str(rest);
    if !used_context && !v.context.is_empty() {
        out.push_str("\n\n");
        out.push_str(v.context);
    }
    if !used_feedback && !v.feedback.is_empty() {
        out.push_str("\n\n");
        out.push_str(v.feedback);
    }
    Ok(out)
}

#[cfg(test)]
mod tests;

// ---- タスク全体の進行(状態の保存と再開) ----

/// 状態を変える権利。engine.rs の中でしか作れない([`TaskState::transition`] が要求する)。
pub struct Token(());

impl Token {
    fn new() -> Token {
        Token(())
    }

    #[cfg(test)]
    pub fn for_tests() -> Token {
        Token(())
    }
}

/// `kojo run` がどこで止まったか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunStop {
    AllDone,
    AwaitingApproval { stage: String },
    Escalated { stage: String, reason: String },
    Rejected { stage: String, reason: String },
}

pub struct TaskRun<'a> {
    pub task_dir: &'a Path,
    pub project: &'a Project,
    pub base_env: &'a [(String, String)],
    pub kill_grace: Duration,
    /// 進み具合を人に見せる。
    pub progress: &'a mut dyn FnMut(&str),
}

/// 止まるところ(承認待ち・エスカレーション・却下・完了)まで進める。
/// 完了した段階はやり直さない。中断された段階は、次の試行番号から再開する。
pub fn run_task(r: &mut TaskRun) -> Result<RunStop, String> {
    let token = Token::new();
    let state_path = r.task_dir.join("state.json");
    let mut state = TaskState::load(&state_path)?;
    let protocol = crate::task::load_task_protocol(r.task_dir)?;
    // worktree の管理ディレクトリは、AI が触れない本体側から求める(worktree の .git は信じない)
    let repo_root = crate::task::repo_root_of(r.task_dir)?;
    let git_dir = crate::worktree::admin_dir(&repo_root, &state.worktree)?;
    let ids: Vec<&str> = protocol.stages.iter().map(|s| s.id.as_str()).collect();
    let state_ids: Vec<&str> = state.stages().iter().map(|s| s.id()).collect();
    if ids != state_ids {
        return Err(format!(
            "state.json の段階 {state_ids:?} が、工程のコピーの段階 {ids:?} と一致しません"
        ));
    }

    for idx in 0..protocol.stages.len() {
        let stage = &protocol.stages[idx];
        match state.stages()[idx].state().clone() {
            StageState::Done => continue,
            StageState::Approved { .. } => {
                state.transition(idx, StageState::Done, &token)?;
                state.save(&state_path)?;
                (r.progress)(&format!("段階 {}: 承認済み → 完了", stage.id));
                continue;
            }
            StageState::AwaitingApproval => {
                // 承認ファイルがあれば読む(不正なら Err で止まる)。無ければ待つ。
                match apply_decision(r.task_dir, &mut state, idx, &protocol)? {
                    None => {
                        return Ok(RunStop::AwaitingApproval {
                            stage: stage.id.clone(),
                        });
                    }
                    Some(Decision::Reject { reason, .. }) => {
                        state.save(&state_path)?;
                        return Ok(RunStop::Rejected {
                            stage: stage.id.clone(),
                            reason,
                        });
                    }
                    Some(Decision::Approve { by }) => {
                        state.transition(idx, StageState::Done, &token)?;
                        state.save(&state_path)?;
                        (r.progress)(&format!("段階 {}: {by} が承認 → 完了", stage.id));
                        continue;
                    }
                }
            }
            StageState::Escalated { reason } => {
                return Ok(RunStop::Escalated {
                    stage: stage.id.clone(),
                    reason,
                });
            }
            StageState::Rejected { reason, .. } => {
                return Ok(RunStop::Rejected {
                    stage: stage.id.clone(),
                    reason,
                });
            }
            StageState::Pending | StageState::Running { .. } | StageState::GateFailed { .. } => {}
        }

        // 試行の途中で kojo が中断されていたら、残った AI やゲートを止めてから続ける
        if let StageState::Running { attempt } = state.stages()[idx].state().clone()
            && let Some(reason) = clean_up_interrupted(r, &state, &protocol, idx, attempt)?
        {
            state.transition(
                idx,
                StageState::Escalated {
                    reason: reason.clone(),
                },
                &token,
            )?;
            state.save(&state_path)?;
            ledger::append(
                r.task_dir,
                &state.task_id,
                Some(&stage.id),
                "escalated",
                json!({"reason": reason}),
            )?;
            return Ok(RunStop::Escalated {
                stage: stage.id.clone(),
                reason,
            });
        }

        let template = match &stage.prompt {
            Some(rel) => Some(crate::task::read_task_prompt(r.task_dir, rel)?),
            None => None,
        };

        let first_attempt = state.stages()[idx].attempts_used() + 1;
        let ctx = StageCtx {
            task_id: &state.task_id.clone(),
            goal: &state.goal.clone(),
            protocol: &protocol,
            project: r.project,
            stage_index: idx,
            prompt_template: template.as_deref(),
            worktree: &state.worktree.clone(),
            git_dir: &git_dir,
            task_dir: r.task_dir,
            base_env: r.base_env,
            kill_grace: r.kill_grace,
        };
        let task_id = state.task_id.clone();
        let log = |event: &str, fields: serde_json::Value| {
            ledger::append(r.task_dir, &task_id, Some(&stage.id), event, fields)
        };
        log(
            "stage_started",
            json!({"first_attempt": first_attempt, "max_attempts": stage.max_attempts}),
        )?;
        let progress = &mut *r.progress;
        let mut on_event = |ev: AttemptEvent| -> Result<(), String> {
            match ev {
                AttemptEvent::Started { attempt } => {
                    state.transition(idx, StageState::Running { attempt }, &token)?;
                    state.save(&state_path)?;
                    log("attempt_started", json!({"attempt": attempt}))?;
                    progress(&format!("段階 {}: 試行 {attempt} を開始", stage.id));
                }
                AttemptEvent::AgentFinished {
                    attempt,
                    argv,
                    run,
                    context,
                } => {
                    let mut f = json!({
                        "attempt": attempt,
                        "agent": stage.agent,
                        "cmd": argv,
                        "duration_ms": run.duration_ms,
                        "stdout": run.stdout,
                        "stderr": run.stderr,
                        "env_names": run.env_names,
                        "killed_leftovers": run.killed_leftovers,
                    });
                    outcome_fields(&mut f, &run.outcome);
                    if let Some(u) = ledger::agent_usage(&run.stdout) {
                        f["usage"] = u;
                    }
                    if let Some((files, bytes)) = context {
                        f["context_files"] = json!(files);
                        f["context_bytes"] = json!(bytes);
                    }
                    log("agent_run", f)?;
                }
                AttemptEvent::StopFinished { attempt, argv, run } => {
                    let mut f = json!({
                        "attempt": attempt,
                        "agent": stage.agent,
                        "cmd": argv,
                        "duration_ms": run.duration_ms,
                        "stdout": run.stdout,
                        "stderr": run.stderr,
                        "env_names": run.env_names,
                    });
                    outcome_fields(&mut f, &run.outcome);
                    log("agent_stop", f)?;
                    progress(&format!(
                        "段階 {}: 時間切れのため停止コマンドを実行({})",
                        stage.id,
                        gate::describe(&run.outcome)
                    ));
                }
                AttemptEvent::GateFinished { attempt, result } => {
                    let mut f = json!({
                        "attempt": attempt,
                        "gate": result.name,
                        "cmd": result.argv,
                        "duration_ms": result.run.duration_ms,
                        "stdout": result.run.stdout,
                        "stderr": result.run.stderr,
                        "passed": result.passed(),
                    });
                    outcome_fields(&mut f, &result.run.outcome);
                    log("gate_result", f)?;
                }
                AttemptEvent::Failed {
                    attempt,
                    check,
                    reason,
                } => {
                    progress(&format!(
                        "段階 {}: 試行 {attempt} は不合格({check})",
                        stage.id
                    ));
                    log(
                        "attempt_failed",
                        json!({"attempt": attempt, "check": check, "reason": reason}),
                    )?;
                    state.transition(
                        idx,
                        StageState::GateFailed {
                            attempt,
                            gate: check,
                        },
                        &token,
                    )?;
                    state.save(&state_path)?;
                }
            }
            Ok(())
        };
        let report = run_stage_from(&ctx, first_attempt, &mut on_event)?;

        if report.outcome == StageOutcome::Passed {
            let attempt = report.attempts.last().map(|a| a.attempt).unwrap_or(0);
            let sha = crate::worktree::commit_all(
                &state.worktree,
                &git_dir,
                &format!("kojo: {} {} (試行 {attempt})", state.task_id, stage.id),
            )?;
            log("stage_passed", json!({"attempt": attempt, "commit": sha}))?;
        }

        match report.outcome {
            StageOutcome::Passed if stage.approval => {
                state.transition(idx, StageState::AwaitingApproval, &token)?;
                state.save(&state_path)?;
                log("awaiting_approval", json!({}))?;
                (r.progress)(&format!("段階 {}: 合格。承認待ち", stage.id));
                return Ok(RunStop::AwaitingApproval {
                    stage: stage.id.clone(),
                });
            }
            StageOutcome::Passed => {
                state.transition(idx, StageState::Done, &token)?;
                state.save(&state_path)?;
                (r.progress)(&format!("段階 {}: 合格", stage.id));
            }
            StageOutcome::Escalated { reason } => {
                state.transition(
                    idx,
                    StageState::Escalated {
                        reason: reason.clone(),
                    },
                    &token,
                )?;
                state.save(&state_path)?;
                log("escalated", json!({"reason": reason}))?;
                return Ok(RunStop::Escalated {
                    stage: stage.id.clone(),
                    reason,
                });
            }
        }
    }
    Ok(RunStop::AllDone)
}

// ---- 承認と却下(§6.1, §7) ----

/// `approvals/<stage>.json` の中身。承認した時点の試行番号と成果物のハッシュに結びつける。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionFile {
    pub task: String,
    pub stage: String,
    /// "approve" か "reject" に完全一致するときだけ受け付ける。
    pub decision: String,
    pub by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub ts_ms: u64,
    /// 承認した時点の、その段階の試行番号。
    pub attempt: u32,
    /// 承認した時点の handoff の成果物と、その `git hash-object`。
    pub outputs: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Approve { by: String },
    Reject { by: String, reason: String },
}

pub fn approval_path(task_dir: &Path, stage: &str) -> PathBuf {
    task_dir.join("approvals").join(format!("{stage}.json"))
}

/// handoff にある、その段階の成果物のハッシュ。
fn output_hashes(
    task_dir: &Path,
    stage: &crate::protocol::Stage,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let dir = handoff_dir(task_dir, &stage.id);
    let mut m = std::collections::BTreeMap::new();
    for o in &stage.outputs {
        let p = gate::check_regular_file(&dir, o)
            .map_err(|e| format!("段階 {:?} の成果物: {e}", stage.id))?;
        m.insert(o.clone(), crate::worktree::hash_file(&p)?);
    }
    Ok(m)
}

/// 承認待ちの段階の「判断の対象」の要約: タスク・段階・試行番号と、handoff の各成果物のハッシュ。
/// 画面(kojo.nvim)は表示した中身のこれを `--expect` で渡し、判断の時点で違えば判断しない。
pub fn outputs_digest(
    task_dir: &Path,
    state: &TaskState,
    idx: usize,
    protocol: &Protocol,
) -> Result<String, String> {
    let stage = protocol
        .stages
        .get(idx)
        .ok_or_else(|| format!("段階 {idx} はありません"))?;
    let mut text = format!(
        "kojo-decision-v1\ntask {}\nstage {}\nattempt {}\n",
        state.task_id,
        stage.id,
        state.stages()[idx].attempts_used()
    );
    for (path, hash) in output_hashes(task_dir, stage)? {
        text.push_str(&format!("output {hash} {path}\n"));
    }
    crate::worktree::hash_bytes(text.as_bytes())
}

/// 承認ファイルを読み、正しければ状態を進める。`AwaitingApproval → Approved` に
/// 進めるのはこの関数だけ。ファイルが無ければ `Ok(None)`(承認待ちのまま)。
/// ファイルが不正(別のタスク・別の段階・試行番号や成果物が違う・値の揺れ)なら Err。
pub fn apply_decision(
    task_dir: &Path,
    state: &mut TaskState,
    idx: usize,
    protocol: &Protocol,
) -> Result<Option<Decision>, String> {
    let token = Token::new();
    let stage = protocol
        .stages
        .get(idx)
        .ok_or_else(|| format!("段階 {idx} はありません"))?;
    if state.stages()[idx].state() != &StageState::AwaitingApproval {
        return Err(format!(
            "段階 {:?} は承認待ちではありません({})",
            stage.id,
            state.stages()[idx].state().label()
        ));
    }
    let path = approval_path(task_dir, &stage.id);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{} を読めません: {e}", path.display())),
    };
    let bad = |why: String| format!("承認ファイル {} が不正です: {why}", path.display());
    let f: DecisionFile = serde_json::from_str(&text).map_err(|e| bad(e.to_string()))?;
    if f.task != state.task_id {
        return Err(bad(format!("task {:?} が違います", f.task)));
    }
    if f.stage != stage.id {
        return Err(bad(format!("stage {:?} が違います", f.stage)));
    }
    if f.by.trim().is_empty() {
        return Err(bad("by が空です".into()));
    }
    let attempt = state.stages()[idx].attempts_used();
    if f.attempt != attempt {
        return Err(bad(format!(
            "試行 {} への判断ですが、今は試行 {attempt} です",
            f.attempt
        )));
    }
    if f.outputs != output_hashes(task_dir, stage)? {
        return Err(bad("判断したあとで成果物が変わっています".into()));
    }
    match f.decision.as_str() {
        "approve" => {
            if f.reason.is_some() {
                return Err(bad("承認に reason があります".into()));
            }
            state.mark_approved(idx, &f.by, &token)?;
            ledger::append(
                task_dir,
                &state.task_id,
                Some(&stage.id),
                "approved",
                json!({"by": f.by, "attempt": f.attempt, "outputs": f.outputs,
                       "file_hash": crate::worktree::hash_file(&path)?}),
            )?;
            Ok(Some(Decision::Approve { by: f.by }))
        }
        "reject" => {
            let reason = f
                .reason
                .filter(|r| !r.trim().is_empty())
                .ok_or_else(|| bad("却下の reason がありません".into()))?;
            state.transition(
                idx,
                StageState::Rejected {
                    by: f.by.clone(),
                    reason: reason.clone(),
                },
                &token,
            )?;
            ledger::append(
                task_dir,
                &state.task_id,
                Some(&stage.id),
                "rejected",
                json!({"by": f.by, "reason": reason, "attempt": f.attempt,
                       "file_hash": crate::worktree::hash_file(&path)?}),
            )?;
            Ok(Some(Decision::Reject { by: f.by, reason }))
        }
        other => Err(bad(format!(
            "decision {other:?} は \"approve\" でも \"reject\" でもありません"
        ))),
    }
}

/// `kojo approve` / `kojo reject`: 承認待ちの段階について判断を書き、すぐに読んで状態に反映する。
/// 承認ファイルは上書きしない(却下は終点なので、1つの段階に判断は1回だけ)。
pub fn decide(
    task_dir: &Path,
    stage_id: &str,
    by: &str,
    reject_reason: Option<&str>,
    expect: Option<&str>,
) -> Result<Decision, String> {
    let state_path = task_dir.join("state.json");
    let mut state = TaskState::load(&state_path)?;
    let protocol = crate::task::load_task_protocol(task_dir)?;
    let idx = protocol
        .stages
        .iter()
        .position(|s| s.id == stage_id)
        .ok_or_else(|| format!("段階 {stage_id:?} はこのタスクにありません"))?;
    if state.stages()[idx].state() != &StageState::AwaitingApproval {
        return Err(format!(
            "段階 {stage_id:?} は承認待ちではありません({})",
            state.stages()[idx].state().label()
        ));
    }
    if by.trim().is_empty() {
        return Err("承認者(--by)が空です".into());
    }
    if let Some(want) = expect {
        let now = outputs_digest(task_dir, &state, idx, &protocol)?;
        if now != want {
            return Err(format!(
                "段階 {stage_id:?} の中身が、見たときから変わっています(--expect {want} / 今 {now})。\
                 見直してから判断してください"
            ));
        }
    }
    let file = DecisionFile {
        task: state.task_id.clone(),
        stage: stage_id.into(),
        decision: if reject_reason.is_some() {
            "reject"
        } else {
            "approve"
        }
        .into(),
        by: by.into(),
        reason: reject_reason.map(String::from),
        ts_ms: crate::task::now_ms(),
        attempt: state.stages()[idx].attempts_used(),
        outputs: output_hashes(task_dir, &protocol.stages[idx])?,
    };
    let json = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    write_new(&approval_path(task_dir, stage_id), json.as_bytes())?;
    let d = apply_decision(task_dir, &mut state, idx, &protocol)?
        .ok_or("書いた承認ファイルを読めません")?;
    state.save(&state_path)?;
    Ok(d)
}

/// 終わり方を記録帳の項目にする(exit_code / signal / timed_out / spawn_error)。
pub fn outcome_fields(f: &mut serde_json::Value, o: &runner::Outcome) {
    use runner::Outcome::*;
    match o {
        Exited(c) => f["exit_code"] = json!(c),
        Signaled(sig) => f["signal"] = json!(sig),
        TimedOut => f["timed_out"] = json!(true),
        SpawnFailed(e) => f["spawn_error"] = json!(e),
    }
}

// ---- ローカル AI(kind = "local-llm"、§6.5) ----

const LOCAL_LLM_SYSTEM: &str = "あなたはファイルの中身を返すだけの担当です。道具は使えません。\n\
返答は次の形の JSON だけにしてください(説明の文章やコードブロックは入れない):\n\
{\"files\": [{\"path\": \"worktree からの相対パス\", \"content\": \"ファイルの中身全体\"}]}\n";

/// llama-server(OpenAI 互換の chat completions)に送る JSON。出力は JSON スキーマで縛る。
pub fn local_llm_request(prompt: &str, writable: &[String], model: Option<&str>) -> String {
    let system = format!(
        "{LOCAL_LLM_SYSTEM}書いてよい場所: {}\n",
        if writable.is_empty() {
            "(なし)".to_string()
        } else {
            writable.join(", ")
        }
    );
    let mut req = json!({
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": prompt},
        ],
        "temperature": 0,
        "stream": false,
        "response_format": {
            "type": "json_schema",
            "json_schema": {"name": "files", "strict": true, "schema": crate::apply::files_schema()},
        },
    });
    if let Some(m) = model {
        req["model"] = json!(m);
    }
    req.to_string()
}

/// context の合計の上限。超えたら切らずに試行を失敗にする(黙って一部だけ見せない)。
pub const CONTEXT_MAX_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone)]
pub struct Context {
    /// 指示に足す文章。
    pub text: String,
    /// (worktree からの相対パス, バイト数)
    pub files: Vec<(String, u64)>,
}

/// 段階の context に当たる worktree のファイルを集めて、指示に足す文章にする。
/// .gitignore されたものと .git は入れない(git ls-files に任せる)。
/// シンボリックリンク(途中を含む)があれば Err(その試行を失敗に)。
pub fn collect_context(
    worktree: &Path,
    git_dir: &Path,
    entries: &[String],
) -> Result<Context, String> {
    let paths = crate::worktree::list_files(worktree, git_dir, entries)?;
    let mut files = Vec::new();
    let mut body = String::new();
    let mut total: u64 = 0;
    for rel in paths {
        // 追跡されているが消えたファイルは飛ばす
        match fs::symlink_metadata(worktree.join(&rel)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            _ => {}
        }
        let p = gate::check_regular_file(worktree, &rel).map_err(|e| format!("context: {e}"))?;
        let bytes = fs::read(&p).map_err(|e| format!("context: {rel} を読めません: {e}"))?;
        total += bytes.len() as u64;
        if total > CONTEXT_MAX_BYTES {
            return Err(format!(
                "context が大きすぎます({total} バイト以上、上限 {CONTEXT_MAX_BYTES})。段階の context を絞ってください"
            ));
        }
        files.push((rel.clone(), bytes.len() as u64));
        match String::from_utf8(bytes) {
            Ok(text) => {
                // 中身に ``` があっても囲みが崩れないよう、それより長い囲みにする
                let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
                let fence = "`".repeat(longest.max(2) + 1);
                body.push_str(&format!("### {rel}\n\n{fence}\n{text}"));
                if !text.ends_with('\n') {
                    body.push('\n');
                }
                body.push_str(&format!("{fence}\n\n"));
            }
            Err(_) => body.push_str(&format!("### {rel}\n\n(UTF-8 ではないため中身は省略)\n\n")),
        }
    }
    let text = if files.is_empty() {
        format!(
            "## 今のファイル(worktree)\n\n(context {} に当たるファイルはまだありません)\n",
            entries.join(", ")
        )
    } else {
        format!(
            "## 今のファイル(worktree の中身。変えるファイルは、中身の全体を返してください)\n\n{body}"
        )
    };
    Ok(Context { text, files })
}

/// command エージェントの cmd の {{task}}・{{worktree}}・{{sandbox}} を埋める(分離用の前置き、例: sbx exec)。
/// task を先に埋める。task id に `{` は入らないので、埋めた値が再び置き換えられることはない。
pub fn agent_argv(cmd: &[String], task: &str, worktree: &Path) -> Vec<String> {
    let wt = worktree.to_string_lossy();
    let sandbox = sandbox_name(task, worktree);
    // 置き換えた値の中は、もう一度置き換えない({{sandbox}} の値には波かっこが無いので先に)
    cmd.iter()
        .map(|a| {
            a.replace("{{sandbox}}", &sandbox)
                .replace("{{task}}", task)
                .replace("{{worktree}}", &wt)
        })
        .collect()
}

/// `{{sandbox}}` の値: `kojo-<task>-<worktree のパスの短いハッシュ>`。
/// worktree のパスはリポジトリごとに違うので、別のプロジェクトで同じタスク id を使ってもぶつからない。
/// ハッシュは FNV-1a(kojo の版や Rust の版が変わっても同じ値になるように、自前で計算する)。
pub fn sandbox_name(task: &str, worktree: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in worktree.to_string_lossy().bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("kojo-{task}-{:08x}", h & 0xffff_ffff)
}

pub fn curl_argv(endpoint: &str, request: &Path) -> Vec<String> {
    vec![
        "curl".into(),
        "-sS".into(),
        "--fail-with-body".into(),
        "-X".into(),
        "POST".into(),
        "-H".into(),
        "Content-Type: application/json".into(),
        "--data-binary".into(),
        format!("@{}", request.display()),
        "--".into(),
        endpoint.into(),
    ]
}

/// llama-server の応答から AI の出力を取り出し、検査してから worktree に書く。
fn apply_local_llm(
    response: &Path,
    worktree: &Path,
    writable: &[String],
) -> Result<Vec<String>, String> {
    let bytes = fs::read(response).map_err(|e| format!("応答を読めません: {e}"))?;
    let v: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("ローカル AI の応答が JSON ではありません: {e}"))?;
    let content = v["choices"][0]["message"]["content"]
        .as_str()
        .ok_or("ローカル AI の応答に choices[0].message.content がありません")?;
    let files = crate::apply::parse_files(content)?;
    crate::apply::apply(worktree, &files, writable)
}
