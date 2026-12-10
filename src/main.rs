//! kojo — AI エージェント作業を決まったコードで管理する進行役。

// まだサブコマンドから使われていないモジュールがある(M3 以降で使い始める)。
#![allow(dead_code)]

mod apply;
mod bench;
mod cli;
mod engine;
mod gate;
mod init;
mod ledger;
mod project;
mod protocol;
mod runner;
mod state;
mod task;
#[cfg(test)]
mod testutil;
mod worktree;

use std::process::ExitCode;

// 端末に出す文字は、すべて `term_safe` を通す(AI の出力の末尾などが混ざるため)。
// このファイルの println!/print!/eprintln! は、下の定義で std のものを置き換えている。
macro_rules! println {
    ($($t:tt)*) => {{ std::println!("{}", $crate::term_safe(&format!($($t)*))) }};
}
macro_rules! print {
    ($($t:tt)*) => {{ std::print!("{}", $crate::term_safe(&format!($($t)*))) }};
}
macro_rules! eprintln {
    ($($t:tt)*) => {{ std::eprintln!("{}", $crate::term_safe(&format!($($t)*))) }};
}

/// 端末を操作できる文字(改行とタブ以外の C0 制御文字、DEL、C1 制御文字)を、
/// `\x1b` や `\u{9b}` のような見える形に置き換える。エスケープシーケンスで端末の表示を
/// 書き換えたり、端末に入力させたりするのを防ぐ。
pub fn term_safe(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' | '\t' => out.push(c),
            '\0'..='\x1f' | '\x7f' => out.push_str(&format!("\\x{:02x}", c as u32)),
            '\u{80}'..='\u{9f}' => out.push_str(&format!("\\u{{{:x}}}", c as u32)),
            _ => out.push(c),
        }
    }
    out
}

use cli::Command;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("エラー: {e}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    match cmd {
        Command::Help => {
            std::print!("{}", cli::USAGE);
            ExitCode::SUCCESS
        }
        Command::Version => {
            println!("kojo {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Init => match init::run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("エラー: {e}");
                ExitCode::FAILURE
            }
        },
        Command::New { id, protocol, goal } => report(cmd_new(&id, &protocol, &goal)),
        Command::Run { id } => match cmd_run(&id) {
            Ok(code) => code,
            Err(e) => {
                eprintln!("エラー: {e}");
                ExitCode::FAILURE
            }
        },
        Command::Status { id, json } => report(cmd_status(id.as_deref(), json)),
        Command::Approve {
            id,
            stage,
            by,
            expect,
        } => report(cmd_decide(&id, &stage, by, None, expect.as_deref())),
        Command::Reject {
            id,
            stage,
            reason,
            by,
            expect,
        } => report(cmd_decide(
            &id,
            &stage,
            by,
            Some(&reason),
            expect.as_deref(),
        )),
        Command::Log { id } => report(cmd_log(&id)),
        Command::Bench { file } => report(cmd_bench(&file)),
    }
}

/// `kojo run` の終了コード。
pub const EXIT_DONE: u8 = 0;
pub const EXIT_AWAITING_APPROVAL: u8 = 10;
pub const EXIT_STOPPED: u8 = 11;

fn report(r: Result<(), String>) -> ExitCode {
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("エラー: {e}");
            ExitCode::FAILURE
        }
    }
}

/// gate_prefix が空なら、ゲート(AI の書いたコードを動かす)が隔離されないことを知らせる。止めはしない。
fn warn_if_gates_not_isolated(project: &project::Project) {
    if project.gate_prefix.is_empty() {
        eprintln!(
            "注意: ゲート(build・test など)は隔離されずに、この PC の上で直接実行されます(.kojo/project.toml の gate_prefix が空)。\n      \
             AI の書いたコード(build.rs・テストなど)が、あなたの権限で動きます。AI 本体の隔離(工程 sbx)とは別の設定です。\n      \
             隔離のしかたは docs/gates.md"
        );
    }
}

/// gate_prefix があれば、AI を動かす前に、前置きだけで `true` を実行して隔離が使えるかを確かめる。
/// (docker が動いていない・イメージが無い、のまま進むと、最初のゲートで落ちて AI が無駄にやり直すため)
fn check_gate_prefix(root: &std::path::Path, project: &project::Project) -> Result<(), String> {
    if project.gate_prefix.is_empty() {
        return Ok(());
    }
    let log = root.join(".kojo");
    // 記録は毎回作り直す(runner は既存のファイルに書かない)
    for f in ["gate-check.stdout", "gate-check.stderr"] {
        match std::fs::remove_file(log.join(f)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("{} を消せません: {e}", log.join(f).display()));
            }
            _ => {}
        }
    }
    let argv = gate::gate_argv(&project.gate_prefix, &["true".to_string()], root);
    let run = runner::run(&runner::Spec {
        argv,
        cwd: root.to_path_buf(),
        env: None,
        stdin: None,
        stdout: log.join("gate-check.stdout"),
        stderr: log.join("gate-check.stderr"),
        timeout: std::time::Duration::from_secs(120),
        pid_file: None,
        kill_grace: std::time::Duration::from_secs(5),
    })?;
    if run.outcome.success() {
        return Ok(());
    }
    let err = std::fs::read_to_string(log.join("gate-check.stderr")).unwrap_or_default();
    let tail: Vec<&str> = err.lines().rev().take(3).collect();
    let tail: Vec<&str> = tail.into_iter().rev().collect();
    let image = project.gate_prefix.last().map(String::as_str).unwrap_or("");
    let mut msg = format!(
        "ゲートの隔離(.kojo/project.toml の gate_prefix)が動きません({:?})。AI は動かしていません。",
        run.outcome
    );
    if !tail.is_empty() {
        msg.push_str(&format!("\n  {}", tail.join("\n  ")));
    }
    if project.gate_prefix.first().map(String::as_str) == Some("docker") {
        msg.push_str(&format!(
            "\n  docker は動いていますか? イメージはありますか? 無ければ: docker pull {image}"
        ));
    }
    msg.push_str("\n  隔離せずに進めるなら、project.toml を gate_prefix = [] に(AI の書いたコードが、この PC で直接動きます)");
    Err(msg)
}

fn home() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(std::path::PathBuf::from)
}

fn cmd_new(id: &str, protocol: &str, goal: &str) -> Result<(), String> {
    let root = init::repo_root()?;
    let st = task::new_task(&root, home().as_deref(), id, protocol, goal)?;
    println!("タスク {} を作りました", st.task_id);
    println!(
        "  工程: {} {} ({})",
        st.protocol_name, st.protocol_version, st.protocol_hash
    );
    println!("  worktree: {}", st.worktree.display());
    println!("  ブランチ: {}", st.branch);
    // 工程に setup_cmd があれば実行する(例: worktree を入れたサンドボックスを作る)
    let dir = task::task_dir(&root, id)?;
    let base_env: Vec<(String, String)> = std::env::vars().collect();
    let r = task::run_hook(
        &dir,
        task::Hook::Setup,
        &base_env,
        std::time::Duration::from_secs(5),
    )?;
    if r.is_some() {
        task::hook_result(task::Hook::Setup, r).map_err(|e| {
            let hint = if protocol == "sbx" {
                "\n工程 sbx は、AI を Docker Sandboxes(sbx)の中で動かします。sbx が入っていて、\
                 `sbx secret set anthropic` で認証を登録してあるか確かめてください。\
                 タスク id に _ や . は使えません。sbx を使わない場合は --protocol basic で作り直してください"
            } else {
                ""
            };
            format!(
                "{e}{hint}\nタスクは作られていますが、準備ができていません。原因を直して手で準備するか、別の id でタスクを作り直してください"
            )
        })?;
        println!("  setup_cmd: 成功");
    }
    Ok(())
}

fn cmd_run(id: &str) -> Result<ExitCode, String> {
    let root = init::repo_root()?;
    let dir = task::task_dir(&root, id)?;
    if !dir.is_dir() {
        return Err(format!("タスク {id:?} がありません"));
    }
    if !task::setup_ready(&dir)? {
        return Err(format!(
            "タスク {id:?} は準備(工程の setup_cmd。例: サンドボックスの作成)が成功していません。AI は動かしていません。\n  \
             原因: {}\n  \
             原因を直してから、別の id でタスクを作り直してください(このタスクの片付けは kojo status に出ます)",
            dir.join("hooks/setup.stderr").display()
        ));
    }
    let project = project::Project::load(&root)?;
    warn_if_gates_not_isolated(&project);
    check_gate_prefix(&root, &project)?;
    let base_env: Vec<(String, String)> = std::env::vars().collect();
    let mut progress = |m: &str| eprintln!("{m}");
    let stop = engine::run_task(&mut engine::TaskRun {
        task_dir: &dir,
        project: &project,
        base_env: &base_env,
        kill_grace: std::time::Duration::from_secs(5),
        progress: &mut progress,
    })?;
    Ok(match stop {
        engine::RunStop::AllDone => {
            println!("完了しました");
            let st = state::TaskState::load(&dir.join("state.json"))?;
            print!("{}", task::merge_hint(&st.branch));
            ExitCode::from(EXIT_DONE)
        }
        engine::RunStop::AwaitingApproval { stage } => {
            println!("承認待ちで止まりました: 段階 {stage}");
            println!("  証拠を確かめてから: kojo approve {id} {stage}");
            ExitCode::from(EXIT_AWAITING_APPROVAL)
        }
        engine::RunStop::Escalated { stage, reason } => {
            println!("エスカレーションで止まりました: 段階 {stage}");
            println!("  理由: {reason}");
            ExitCode::from(EXIT_STOPPED)
        }
        engine::RunStop::Rejected { stage, reason } => {
            println!("却下されています: 段階 {stage}: {reason}");
            ExitCode::from(EXIT_STOPPED)
        }
    })
}

fn cmd_decide(
    id: &str,
    stage: &str,
    by: Option<String>,
    reject_reason: Option<&str>,
    expect: Option<&str>,
) -> Result<(), String> {
    let root = init::repo_root()?;
    let dir = task::task_dir(&root, id)?;
    if !dir.is_dir() {
        return Err(format!("タスク {id:?} がありません"));
    }
    let by = match by {
        Some(b) => b,
        None => ["USER", "LOGNAME"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
            .ok_or("承認者が分かりません。--by <name> を指定してください")?,
    };
    match engine::decide(&dir, stage, &by, reject_reason, expect)? {
        engine::Decision::Approve { by } => {
            println!("段階 {stage} を {by} が承認しました。続けるには: kojo run {id}")
        }
        engine::Decision::Reject { by, reason } => {
            println!("段階 {stage} を {by} が却下しました: {reason}");
            println!("  却下は終点です。続けるには新しいタスクを作ってください。");
        }
    }
    Ok(())
}

fn cmd_status(id: Option<&str>, json: bool) -> Result<(), String> {
    let root = init::repo_root()?;
    if json {
        let v = match id {
            Some(id) => task::detail_json(&root, id)?,
            None => task::list_json(&root, home().as_deref())?,
        };
        // JSON は制御文字をエスケープ済み。term_safe を通すと JSON として壊れるので、そのまま出す
        std::println!("{}", serde_json::to_string(&v).map_err(|e| e.to_string())?);
        return Ok(());
    }
    match id {
        Some(id) => print!("{}", task::detail(&root, id)?),
        None => {
            let tasks = task::list(&root)?;
            if tasks.is_empty() {
                println!("タスクはありません");
            }
            for (id, st) in tasks {
                match st {
                    Ok(st) => println!("{id:<16} {}", task::summary(&st)),
                    Err(e) => println!("{id:<16} (壊れています: {e})"),
                }
            }
            if let Some(h) = home() {
                let stale = task::stale_worktrees(&root, &h)?;
                if !stale.is_empty() {
                    println!("\n不要になった worktree(自動では消しません。消すのは人です):");
                    for s in stale {
                        println!("  {}  ({})", s.path.display(), s.reason);
                        for c in &s.cleanup {
                            println!("    {}", task::shell_line(c));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn cmd_bench(file: &str) -> Result<(), String> {
    let root = init::repo_root()?;
    let project = project::Project::load(&root)?;
    warn_if_gates_not_isolated(&project);
    check_gate_prefix(&root, &project)?;
    let base_env: Vec<(String, String)> = std::env::vars().collect();
    let mut progress = |m: &str| eprintln!("{m}");
    let r = bench::run(
        &root,
        home().as_deref(),
        std::path::Path::new(file),
        &project,
        &base_env,
        std::time::Duration::from_secs(5),
        &mut progress,
    )?;
    let text = std::fs::read_to_string(r.run_dir.join("bench.toml")).map_err(|e| e.to_string())?;
    let b = bench::Bench::parse(&text)?;
    print!("{}", bench::summary_table(&b, &r.rows));
    println!("結果: {}", r.run_dir.join("results.csv").display());
    println!("まとめ: {}", r.run_dir.join("summary.csv").display());
    Ok(())
}

fn cmd_log(id: &str) -> Result<(), String> {
    let root = init::repo_root()?;
    let dir = task::task_dir(&root, id)?;
    if !dir.is_dir() {
        return Err(format!("タスク {id:?} がありません"));
    }
    let p = ledger::path(&dir);
    let text =
        std::fs::read_to_string(&p).map_err(|e| format!("{} を読めません: {e}", p.display()))?;
    print!("{}", ledger::render(&text));
    Ok(())
}

#[cfg(test)]
mod term_tests {
    use super::term_safe;

    #[test]
    fn control_characters_are_made_visible() {
        assert_eq!(term_safe("a\x1b[2Jb"), "a\\x1b[2Jb");
        assert_eq!(
            term_safe("\x1b]52;c;ZXZpbA==\x07"),
            "\\x1b]52;c;ZXZpbA==\\x07"
        );
        assert_eq!(term_safe("x\ry"), "x\\x0dy");
        assert_eq!(term_safe("\x7f\0"), "\\x7f\\x00");
        // C1 の CSI(U+009B)は、端末によっては ESC [ と同じに働く
        assert_eq!(term_safe("\u{9b}31m"), "\\u{9b}31m");
        // 改行・タブ・日本語・絵文字はそのまま
        assert_eq!(term_safe("段階\tb\n理由: ✅"), "段階\tb\n理由: ✅");
    }
}
