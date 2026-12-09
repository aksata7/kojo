//! 外部コマンドの実行(§3)。
//!
//! - 起動時に新しいプロセスグループを作る(`process_group(0)`)。
//! - 標準出力・標準エラーはファイルに保存する(既存のファイルは上書きしない)。
//! - `try_wait()` を一定間隔で見て、時間切れなら `kill -TERM -- -<pgid>` を外部コマンドで送り、
//!   猶予のあとまだ残っていれば `kill -KILL -- -<pgid>`。
//! - 正常に終わったあとでも、グループに残ったプロセス(裏で起動された孫など)は同じ手順で止める。
//! - `pid_file` があれば、起動した直後にグループ ID と起動時刻を書く。kojo 自身が中断された
//!   (Ctrl+C など。子は別グループなので止まらない)あと、再開したときに残りを止めるのに使う。

use std::fs::{self, File, OpenOptions};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);

/// 実行の指定。
#[derive(Debug, Clone)]
pub struct Spec {
    pub argv: Vec<String>,
    pub cwd: PathBuf,
    /// `None`: kojo の環境変数を引き継ぐ。
    /// `Some(vars)`: 環境変数を空にしてから `vars` だけを渡す(`env_clear()`)。
    pub env: Option<Vec<(String, String)>>,
    /// 標準入力に流すファイル。`None` なら空(/dev/null)。
    pub stdin: Option<PathBuf>,
    pub stdout: PathBuf,
    pub stderr: PathBuf,
    pub timeout: Duration,
    /// 起動した直後に「グループ ID と起動時刻」を書くファイル(任意。既存なら上書きしない)。
    pub pid_file: Option<PathBuf>,
    /// TERM を送ってから KILL を送るまでの猶予。
    pub kill_grace: Duration,
}

/// どう終わったか。成功は `Exited(0)` だけ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Exited(i32),
    Signaled(i32),
    TimedOut,
    /// 起動できなかった(コマンドが存在しない、実行権限がない、など)。
    SpawnFailed(String),
}

impl Outcome {
    pub fn success(&self) -> bool {
        matches!(self, Outcome::Exited(0))
    }
}

#[derive(Debug, Clone)]
pub struct RunResult {
    pub outcome: Outcome,
    pub duration_ms: u64,
    pub stdout: PathBuf,
    pub stderr: PathBuf,
    /// 子に渡した環境変数の名前(値は残さない)。`env` が `None` のときは空。
    pub env_names: Vec<String>,
    /// 終了後(または時間切れ後)に、グループに残ったプロセスを止める必要があったか。
    pub killed_leftovers: bool,
}

/// コマンドを実行する。`Err` は kojo 側の問題(出力ファイルを作れない、など)だけ。
/// 子プロセス側の失敗はすべて `Outcome` で返す。
pub fn run(spec: &Spec) -> Result<RunResult, String> {
    let out = create_log(&spec.stdout)?;
    let err = create_log(&spec.stderr)?;
    let env_names = match &spec.env {
        Some(vars) => {
            let mut names: Vec<String> = vars.iter().map(|(k, _)| k.clone()).collect();
            names.sort();
            names.dedup();
            names
        }
        None => Vec::new(),
    };
    let result = |outcome, start: Instant, killed_leftovers| RunResult {
        outcome,
        duration_ms: start.elapsed().as_millis() as u64,
        stdout: spec.stdout.clone(),
        stderr: spec.stderr.clone(),
        env_names: env_names.clone(),
        killed_leftovers,
    };

    let start = Instant::now();
    let Some((program, args)) = spec.argv.split_first() else {
        return Ok(result(
            Outcome::SpawnFailed("コマンドが空です".into()),
            start,
            false,
        ));
    };
    let stdin = match &spec.stdin {
        Some(p) => match File::open(p) {
            Ok(f) => Stdio::from(f),
            Err(e) => {
                return Err(format!(
                    "標準入力のファイル {} を開けません: {e}",
                    p.display()
                ));
            }
        },
        None => Stdio::null(),
    };

    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&spec.cwd)
        .stdin(stdin)
        .stdout(out)
        .stderr(err)
        .process_group(0);
    if let Some(vars) = &spec.env {
        cmd.env_clear();
        cmd.envs(vars.iter().map(|(k, v)| (k, v)));
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Ok(result(
                Outcome::SpawnFailed(format!("{program} を起動できません: {e}")),
                start,
                false,
            ));
        }
    };
    // process_group(0) なので、グループ ID は子の PID と同じ。
    let pgid = child.id();
    if let Some(pf) = &spec.pid_file {
        let start_time = proc_start_time(pgid).unwrap_or_else(|| "-".into());
        let written = create_log(pf).and_then(|mut f| {
            use std::io::Write;
            writeln!(f, "{pgid} {start_time}")
                .map_err(|e| format!("{} に書けません: {e}", pf.display()))
        });
        if let Err(e) = written {
            // 記録できないまま動かすと、中断されたときに止められない。止めてから失敗にする
            stop_group(pgid, spec.kill_grace);
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    }

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let killed = stop_group(pgid, spec.kill_grace);
                return Ok(result(outcome_of(status), start, killed));
            }
            Ok(None) => {}
            Err(e) => {
                // 状態を取れないときは安全側に倒し、止めて失敗扱いにする。
                stop_group(pgid, spec.kill_grace);
                let _ = child.kill();
                let _ = child.wait();
                return Ok(result(
                    Outcome::SpawnFailed(format!("子プロセスの状態を取得できません: {e}")),
                    start,
                    true,
                ));
            }
        }
        if start.elapsed() >= spec.timeout {
            // 直接の子がまだ回収されていない(PID が再利用されない)うちにグループへ送る。
            signal_group(pgid, "TERM");
            let deadline = Instant::now() + spec.kill_grace;
            while Instant::now() < deadline {
                let _ = child.try_wait();
                if !group_alive(pgid) {
                    break;
                }
                sleep(POLL);
            }
            if group_alive(pgid) {
                signal_group(pgid, "KILL");
            }
            // 直接の子は KILL で必ず終わる。念のため直接も止めて回収する。
            let _ = child.kill();
            let _ = child.wait();
            return Ok(result(Outcome::TimedOut, start, true));
        }
        sleep(POLL);
    }
}

fn outcome_of(status: ExitStatus) -> Outcome {
    match (status.code(), status.signal()) {
        (Some(c), _) => Outcome::Exited(c),
        (None, Some(s)) => Outcome::Signaled(s),
        // どちらも取れないことは通常ないが、成功とはみなさない。
        (None, None) => Outcome::Signaled(-1),
    }
}

/// 証拠のファイルなので、既存のものは上書きしない。
fn create_log(path: &Path) -> Result<File, String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{} を作れません: {e}", dir.display()))?;
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| format!("{} を作れません: {e}", path.display()))
}

/// グループにまだプロセスが残っていれば TERM → 猶予 → KILL で止める。
/// 何か残っていたら true。
fn stop_group(pgid: u32, grace: Duration) -> bool {
    if !group_alive(pgid) {
        return false;
    }
    signal_group(pgid, "TERM");
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if !group_alive(pgid) {
            return true;
        }
        sleep(POLL);
    }
    if group_alive(pgid) {
        signal_group(pgid, "KILL");
    }
    true
}

fn kill_cmd(args: &[&str]) -> bool {
    Command::new("kill")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn signal_group(pgid: u32, sig: &str) -> bool {
    kill_cmd(&[&format!("-{sig}"), "--", &format!("-{pgid}")])
}

/// グループに(ゾンビを含めて)プロセスが残っているか。
fn group_alive(pgid: u32) -> bool {
    kill_cmd(&["-0", "--", &format!("-{pgid}")])
}

/// `/proc/<pid>/stat` の起動時刻(22 番目の欄、起動からのクロック数)。Linux のみ。
fn proc_start_time(pid: u32) -> Option<String> {
    let s = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // 形式: "pid (comm) state ppid pgrp ..."。comm に空白や ')' があっても、最後の ')' の後から数える
    let (_, rest) = s.rsplit_once(')')?;
    rest.split_whitespace().nth(19).map(String::from)
}

/// `pid_file` に記録したグループが、まだ残っていれば止める(TERM → 猶予 → KILL)。
/// - 残っていて止めたら `Ok(Some(pgid))`、残っていなければ `Ok(None)`。
/// - グループ ID の番号が別のプロセスに使い回されていないか、先頭のプロセスの起動時刻で確かめる。
///   先頭のプロセスが同じ番号で起動時刻が違えば、別のグループなので触らない。
///   (先頭のプロセスだけが終わって、ほかが残っている間は、その番号は使い回されない)
pub fn stop_recorded_group(pid_file: &Path, grace: Duration) -> Result<Option<u32>, String> {
    let text = fs::read_to_string(pid_file)
        .map_err(|e| format!("{} を読めません: {e}", pid_file.display()))?;
    let mut it = text.split_whitespace();
    let pgid: u32 = it
        .next()
        .and_then(|p| p.parse().ok())
        .filter(|p| *p > 1)
        .ok_or_else(|| format!("{} の形式が正しくありません", pid_file.display()))?;
    let recorded = it.next().unwrap_or("-");
    if !group_alive(pgid) {
        return Ok(None);
    }
    if let Some(now) = proc_start_time(pgid)
        && recorded != "-"
        && now != recorded
    {
        return Ok(None);
    }
    stop_group(pgid, grace);
    Ok(Some(pgid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique_dir;

    fn spec(dir: &Path, argv: &[&str], timeout_ms: u64) -> Spec {
        Spec {
            argv: argv.iter().map(|s| s.to_string()).collect(),
            cwd: dir.to_path_buf(),
            env: None,
            stdin: None,
            stdout: dir.join("out.txt"),
            stderr: dir.join("err.txt"),
            timeout: Duration::from_millis(timeout_ms),
            pid_file: None,
            kill_grace: Duration::from_millis(300),
        }
    }

    fn sh(dir: &Path, script: &str, timeout_ms: u64) -> Spec {
        spec(dir, &["/bin/sh", "-c", script], timeout_ms)
    }

    /// PID のプロセスが終わっているか(存在しない、またはゾンビ)。Linux のみ。
    fn dead(pid: &str) -> bool {
        match fs::read_to_string(format!("/proc/{}/stat", pid.trim())) {
            Err(_) => true,
            // 形式: "pid (comm) S ..." — comm に空白があっても最後の ')' の後が状態
            Ok(s) => s
                .rsplit_once(") ")
                .map(|(_, r)| r.starts_with('Z'))
                .unwrap_or(false),
        }
    }

    fn wait_dead(pid: &str) -> bool {
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if dead(pid) {
                return true;
            }
            sleep(POLL);
        }
        false
    }

    #[test]
    fn dead_detects_live_process() {
        // dead() がいつも true を返すと孫のテストが無意味になるので、その確認
        let mut c = Command::new("sleep").arg("100").spawn().unwrap();
        let pid = c.id().to_string();
        assert!(
            !dead(&pid),
            "/proc が読めない環境ではこのテストは成り立たない"
        );
        c.kill().unwrap();
        c.wait().unwrap();
        assert!(dead(&pid));
    }

    #[test]
    fn exit_codes() {
        let d = unique_dir("runner_codes");
        for (i, (script, want)) in [("true", 0), ("false", 1), ("exit 7", 7), ("exit 255", 255)]
            .into_iter()
            .enumerate()
        {
            let sub = d.join(i.to_string());
            let r = run(&sh(&sub, script, 5000)).unwrap();
            assert_eq!(r.outcome, Outcome::Exited(want), "{script}");
            assert_eq!(r.outcome.success(), want == 0);
        }
    }

    #[test]
    fn stdout_and_stderr_saved_separately() {
        let d = unique_dir("runner_out");
        // 複数行、CRLF、末尾に改行なし、をそのまま残す
        let r = run(&sh(&d, "printf 'a\\nb\\r\\nc'; printf 'E1\\nE2' >&2", 5000)).unwrap();
        assert!(r.outcome.success());
        assert_eq!(fs::read(&r.stdout).unwrap(), b"a\nb\r\nc");
        assert_eq!(fs::read(&r.stderr).unwrap(), b"E1\nE2");
    }

    #[test]
    fn existing_log_is_not_overwritten() {
        let d = unique_dir("runner_nooverwrite");
        fs::write(d.join("out.txt"), "evidence").unwrap();
        assert!(run(&sh(&d, "echo new", 5000)).is_err());
        assert_eq!(fs::read_to_string(d.join("out.txt")).unwrap(), "evidence");
    }

    #[test]
    fn log_dirs_are_created() {
        let d = unique_dir("runner_mkdir");
        let mut s = sh(&d, "echo hi", 5000);
        s.stdout = d.join("a/b/out.txt");
        s.stderr = d.join("a/b/err.txt");
        assert!(run(&s).unwrap().outcome.success());
        assert_eq!(fs::read_to_string(d.join("a/b/out.txt")).unwrap(), "hi\n");
    }

    #[test]
    fn missing_command_fails_to_spawn() {
        let d = unique_dir("runner_missing");
        let r = run(&spec(&d, &["/nonexistent/kojo-no-such-cmd"], 5000)).unwrap();
        assert!(
            matches!(r.outcome, Outcome::SpawnFailed(_)),
            "{:?}",
            r.outcome
        );
        assert!(!r.outcome.success());
        let r = run(&spec(&d.join("2"), &[], 5000)).unwrap();
        assert!(matches!(r.outcome, Outcome::SpawnFailed(_)));
    }

    #[test]
    fn not_executable_fails_to_spawn() {
        let d = unique_dir("runner_noexec");
        fs::write(d.join("script"), "#!/bin/sh\nexit 0\n").unwrap();
        let p = d.join("script").to_string_lossy().into_owned();
        let r = run(&spec(&d, &[&p], 5000)).unwrap();
        assert!(
            matches!(r.outcome, Outcome::SpawnFailed(_)),
            "{:?}",
            r.outcome
        );
    }

    #[test]
    fn killed_by_signal() {
        let d = unique_dir("runner_signal");
        let r = run(&sh(&d, "kill -9 $$", 5000)).unwrap();
        assert_eq!(r.outcome, Outcome::Signaled(9));
        assert!(!r.outcome.success());
        let r = run(&sh(&d.join("2"), "kill -TERM $$", 5000)).unwrap();
        assert_eq!(r.outcome, Outcome::Signaled(15));
    }

    #[test]
    fn timeout_stops_process() {
        let d = unique_dir("runner_timeout");
        let t = Instant::now();
        let r = run(&spec(&d, &["sleep", "100"], 300)).unwrap();
        assert_eq!(r.outcome, Outcome::TimedOut);
        assert!(!r.outcome.success());
        assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
        assert!(r.duration_ms >= 300);
    }

    #[test]
    fn timeout_kills_grandchildren() {
        let d = unique_dir("runner_grandchild");
        // 孫を2つ作り、PID を書き出してから待つ
        let script = "sleep 100 & echo $! > pid1; sh -c 'sleep 100' & echo $! > pid2; wait";
        let r = run(&sh(&d, script, 500)).unwrap();
        assert_eq!(r.outcome, Outcome::TimedOut);
        for f in ["pid1", "pid2"] {
            let pid = fs::read_to_string(d.join(f)).unwrap();
            assert!(wait_dead(&pid), "孫 {f}={} が残っている", pid.trim());
        }
    }

    #[test]
    fn term_ignored_then_kill() {
        let d = unique_dir("runner_ignore_term");
        // TERM を無視する(無視は exec 先の sleep にも引き継がれる)
        let script = "trap '' TERM; sleep 100 & echo $! > pid; wait";
        let t = Instant::now();
        let r = run(&sh(&d, script, 300)).unwrap();
        assert_eq!(r.outcome, Outcome::TimedOut);
        let pid = fs::read_to_string(d.join("pid")).unwrap();
        assert!(
            wait_dead(&pid),
            "TERM を無視した孫 {} が残っている",
            pid.trim()
        );
        assert!(t.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn leftover_background_process_is_stopped_after_exit() {
        let d = unique_dir("runner_leftover");
        let r = run(&sh(
            &d,
            "sleep 100 > /dev/null 2>&1 & echo $! > pid; exit 0",
            5000,
        ))
        .unwrap();
        assert_eq!(r.outcome, Outcome::Exited(0));
        assert!(r.killed_leftovers);
        let pid = fs::read_to_string(d.join("pid")).unwrap();
        assert!(
            wait_dead(&pid),
            "裏に残った {} が止まっていない",
            pid.trim()
        );
    }

    #[test]
    fn no_leftovers_reported_when_clean() {
        let d = unique_dir("runner_clean");
        let r = run(&sh(&d, "true", 5000)).unwrap();
        assert!(!r.killed_leftovers);
    }

    #[test]
    fn env_cleared_and_names_recorded() {
        let d = unique_dir("runner_env");
        let mut s = sh(
            &d,
            "echo \"${FOO-unset} ${HOME-unset} ${KOJO_SECRET-unset}\"",
            5000,
        );
        s.env = Some(vec![
            ("FOO".into(), "bar".into()),
            ("LANG".into(), "C".into()),
        ]);
        // 子の env を空にするので、親の環境変数(HOME など)は見えない
        let r = run(&s).unwrap();
        assert!(r.outcome.success());
        assert_eq!(fs::read_to_string(&r.stdout).unwrap(), "bar unset unset\n");
        assert_eq!(r.env_names, ["FOO", "LANG"]);
    }

    #[test]
    fn env_inherited_when_none() {
        let d = unique_dir("runner_env_inherit");
        let r = run(&sh(&d, "echo \"${PATH:+has-path}\"", 5000)).unwrap();
        assert_eq!(fs::read_to_string(&r.stdout).unwrap(), "has-path\n");
        assert!(r.env_names.is_empty());
    }

    #[test]
    fn stdin_from_file_and_cwd() {
        let d = unique_dir("runner_stdin");
        fs::write(d.join("in.txt"), "prompt\r\nline2").unwrap();
        let mut s = sh(&d, "cat; pwd >&2", 5000);
        s.stdin = Some(d.join("in.txt"));
        let r = run(&s).unwrap();
        assert_eq!(fs::read_to_string(&r.stdout).unwrap(), "prompt\r\nline2");
        let cwd = fs::read_to_string(&r.stderr).unwrap();
        assert_eq!(
            fs::canonicalize(cwd.trim()).unwrap(),
            fs::canonicalize(&d).unwrap()
        );
        // 標準入力の指定が無ければ空(待ち続けない)
        let r = run(&sh(&d.join("2"), "cat", 2000)).unwrap();
        assert_eq!(r.outcome, Outcome::Exited(0));
    }

    #[test]
    fn missing_stdin_file_is_error() {
        let d = unique_dir("runner_stdin_missing");
        let mut s = sh(&d, "cat", 2000);
        s.stdin = Some(d.join("nope.txt"));
        assert!(run(&s).is_err());
    }

    #[test]
    fn pid_file_records_group_and_start_time() {
        let d = unique_dir("run_pidfile");
        let mut s = sh(&d, "echo $$", 2000);
        s.pid_file = Some(d.join("agent.pgid"));
        let r = run(&s).unwrap();
        assert_eq!(r.outcome, Outcome::Exited(0));
        let rec = fs::read_to_string(d.join("agent.pgid")).unwrap();
        let mut it = rec.split_whitespace();
        // グループ ID は子(シェル)の PID と同じ
        assert_eq!(
            it.next().unwrap(),
            fs::read_to_string(&s.stdout).unwrap().trim()
        );
        assert!(it.next().unwrap().parse::<u64>().is_ok(), "{rec}");
        // 終わったグループは、もう止めるものが無い
        assert_eq!(
            stop_recorded_group(&d.join("agent.pgid"), Duration::from_millis(200)).unwrap(),
            None
        );
        // 既存の記録は上書きしない
        assert!(run(&s).is_err());
    }

    /// kojo が中断されて残ったグループ(ここでは自分で別グループに起動したもの)を、記録から止める。
    #[test]
    fn stop_recorded_group_stops_leftover() {
        let d = unique_dir("run_leftover");
        let mut child = Command::new("/bin/sh")
            .args(["-c", "sleep 30 & sleep 30; wait"])
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id();
        let pf = d.join("agent.pgid");
        fs::write(&pf, format!("{pgid} {}\n", proc_start_time(pgid).unwrap())).unwrap();
        assert_eq!(
            stop_recorded_group(&pf, Duration::from_millis(300)).unwrap(),
            Some(pgid)
        );
        let st = child.wait().unwrap();
        assert!(st.signal().is_some(), "{st:?}");
        // 孫(裏の sleep)も止まった
        let until = Instant::now() + Duration::from_secs(3);
        while group_alive(pgid) && Instant::now() < until {
            sleep(POLL);
        }
        assert!(!group_alive(pgid));
    }

    /// 記録の起動時刻が違えば、番号が別のプロセスに使い回されたとみなして触らない。
    #[test]
    fn stop_recorded_group_ignores_reused_id() {
        let d = unique_dir("run_reused");
        let mut child = Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let pgid = child.id();
        let pf = d.join("agent.pgid");
        fs::write(&pf, format!("{pgid} 1\n")).unwrap();
        assert_eq!(
            stop_recorded_group(&pf, Duration::from_millis(200)).unwrap(),
            None
        );
        assert!(child.try_wait().unwrap().is_none(), "止めていない");
        stop_group(pgid, Duration::from_millis(200));
        let _ = child.wait();
        // 壊れた記録はエラー
        fs::write(&pf, "abc\n").unwrap();
        assert!(stop_recorded_group(&pf, Duration::from_millis(200)).is_err());
        fs::write(&pf, "1 5\n").unwrap();
        assert!(
            stop_recorded_group(&pf, Duration::from_millis(200)).is_err(),
            "init は対象外"
        );
    }
}
