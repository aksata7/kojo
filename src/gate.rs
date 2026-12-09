//! ゲートの判定。
//!
//! - 成果物(`outputs`)がすべて、worktree の中の普通のファイルとして存在するか。
//! - 判定ファイル(§6.3)の verdict が "PASS" に完全一致するか。
//! - ゲートのコマンドが終了コード 0 で終わるか(それ以外はすべて不合格)。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::runner::{self, Outcome, RunResult, Spec};

/// 成果物を確かめる。worktree 自体からたどって、途中のディレクトリも含めて
/// シンボリックリンクがあれば不合格(worktree の外のファイルを持ち出させない)。
/// 問題のあったものをすべて返す。
pub fn check_outputs(worktree: &Path, outputs: &[String]) -> Result<(), Vec<String>> {
    let errs: Vec<String> = outputs
        .iter()
        .filter_map(|o| check_regular_file(worktree, o).err())
        .collect();
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

/// `rel` が worktree の中の普通のファイルで、途中にシンボリックリンクが無いこと。
pub fn check_regular_file(worktree: &Path, rel: &str) -> Result<PathBuf, String> {
    let mut path = worktree.to_path_buf();
    let parts: Vec<&str> = rel
        .split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .collect();
    if parts.is_empty() || parts.contains(&"..") {
        return Err(format!("{rel}: 不正なパスです"));
    }
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => return Err(format!("{rel}: ありません")),
        };
        if meta.file_type().is_symlink() {
            return Err(format!("{rel}: シンボリックリンクを含みます"));
        }
        let last = i + 1 == parts.len();
        if last && !meta.is_file() {
            return Err(format!("{rel}: 普通のファイルではありません"));
        }
        if !last && !meta.is_dir() {
            return Err(format!("{rel}: 途中がディレクトリではありません"));
        }
    }
    Ok(path)
}

/// 判定ファイルの中身。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail { findings: Vec<serde_json::Value> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VerdictFile {
    verdict: String,
    #[serde(default)]
    findings: Vec<serde_json::Value>,
}

/// 判定ファイルを読む。`verdict` が "PASS" か "FAIL" に完全一致するときだけ受け付ける。
/// 空白・大文字小文字の違い・それ以外の値・壊れた JSON・重複したキーは、すべて不正(Err)。
pub fn parse_verdict(bytes: &[u8]) -> Result<Verdict, String> {
    let v: VerdictFile =
        serde_json::from_slice(bytes).map_err(|e| format!("判定ファイルが不正です: {e}"))?;
    match v.verdict.as_str() {
        "PASS" => Ok(Verdict::Pass),
        "FAIL" => Ok(Verdict::Fail {
            findings: v.findings,
        }),
        other => Err(format!(
            "判定ファイルの verdict {other:?} は \"PASS\" でも \"FAIL\" でもありません"
        )),
    }
}

/// `gate_prefix` を前に付けたゲートのコマンド。`{{worktree}}` は前置きの中だけで置き換える。
pub fn gate_argv(prefix: &[String], gate: &[String], worktree: &Path) -> Vec<String> {
    let wt = worktree.to_string_lossy();
    prefix
        .iter()
        .map(|a| a.replace("{{worktree}}", &wt))
        .chain(gate.iter().cloned())
        .collect()
}

#[derive(Debug, Clone)]
pub struct GateResult {
    pub name: String,
    pub argv: Vec<String>,
    pub run: RunResult,
}

impl GateResult {
    pub fn passed(&self) -> bool {
        self.run.outcome.success()
    }
}

/// ゲートを順に実行する。1つ失敗したら、そこで止める(後のゲートは実行しない)。
/// 戻り値は実行したゲートの結果(最後の1つが失敗なら不合格)。
#[allow(clippy::too_many_arguments)]
pub fn run_gates(
    names: &[String],
    commands: &std::collections::BTreeMap<String, Vec<String>>,
    prefix: &[String],
    worktree: &Path,
    log_dir: &Path,
    timeout: Duration,
    kill_grace: Duration,
) -> Result<Vec<GateResult>, String> {
    let mut results = Vec::new();
    for name in names {
        let cmd = commands
            .get(name)
            .ok_or_else(|| format!("ゲート {name:?} が project.toml にありません"))?;
        let argv = gate_argv(prefix, cmd, worktree);
        let run = runner::run(&Spec {
            argv: argv.clone(),
            cwd: worktree.to_path_buf(),
            env: None,
            stdin: None,
            stdout: log_dir.join(format!("gate-{name}.stdout")),
            stderr: log_dir.join(format!("gate-{name}.stderr")),
            timeout,
            // kojo が中断されても、再開したときに残ったゲート(AI のコード)を止められるように記録する
            pid_file: Some(log_dir.join(format!("gate-{name}.pgid"))),
            kill_grace,
        })?;
        let ok = run.outcome.success();
        results.push(GateResult {
            name: name.clone(),
            argv,
            run,
        });
        if !ok {
            break;
        }
    }
    Ok(results)
}

/// 結果を人と AI に伝えるための短い説明。
pub fn describe(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Exited(c) => format!("終了コード {c}"),
        Outcome::Signaled(s) => format!("シグナル {s} で終了"),
        Outcome::TimedOut => "時間切れ".into(),
        Outcome::SpawnFailed(e) => format!("起動できない({e})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique_dir;
    use std::collections::BTreeMap;
    use std::os::unix::fs::symlink;

    // ---- 判定ファイル ----

    fn pv(s: &str) -> Result<Verdict, String> {
        parse_verdict(s.as_bytes())
    }

    #[test]
    fn verdict_pass_and_fail() {
        assert_eq!(pv(r#"{"verdict":"PASS","findings":[]}"#), Ok(Verdict::Pass));
        assert_eq!(pv(r#"{"verdict":"PASS"}"#), Ok(Verdict::Pass));
        // CRLF・前後の空白・末尾の改行なしは JSON として問題ない
        assert_eq!(
            pv("\r\n  {\r\n\"verdict\": \"PASS\"\r\n}\r\n"),
            Ok(Verdict::Pass)
        );
        assert_eq!(pv("{\"verdict\":\"PASS\"}"), Ok(Verdict::Pass));
        let f = pv(r#"{"verdict":"FAIL","findings":[{"file":"src/x.rs","line":10,"note":"n"},{"note":"m"}]}"#)
            .unwrap();
        let Verdict::Fail { findings } = f else {
            panic!()
        };
        assert_eq!(findings.len(), 2);
    }

    #[test]
    fn verdict_strict_values() {
        for bad in [
            r#"{"verdict":"pass"}"#,
            r#"{"verdict":"Pass"}"#,
            r#"{"verdict":" PASS"}"#,
            r#"{"verdict":"PASS "}"#,
            r#"{"verdict":"PASS\n"}"#,
            r#"{"verdict":"PASS\r\n"}"#,
            r#"{"verdict":"PASSED"}"#,
            r#"{"verdict":"PASS/FAIL"}"#,
            r#"{"verdict":""}"#,
            r#"{"verdict":true}"#,
            r#"{"verdict":1}"#,
            r#"{"verdict":null}"#,
            r#"{"verdict":["PASS"]}"#,
            r#"{"verdict":{"value":"PASS"}}"#,
        ] {
            assert!(pv(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn verdict_only_mentioned_is_not_pass() {
        for bad in [
            // 判定がコメントや別の文脈に含まれているだけ
            r#"{"findings":[{"note":"verdict: PASS"}]}"#,
            r#"{"result":"PASS"}"#,
            r#"{"findings":[],"comment":"\"verdict\":\"PASS\""}"#,
            "// verdict: PASS\n{\"verdict\":\"FAIL\"}",
            "PASS",
            "\"PASS\"",
            "verdict: PASS",
            "```json\n{\"verdict\":\"PASS\"}\n```",
            "The verdict is {\"verdict\":\"PASS\"}",
        ] {
            assert!(!matches!(pv(bad), Ok(Verdict::Pass)), "{bad}");
        }
    }

    #[test]
    fn verdict_broken_inputs() {
        for bad in [
            "",
            "   ",
            "\r\n",
            "{",
            "{\"verdict\":\"PASS\"",
            "[]",
            "[{\"verdict\":\"PASS\"}]",
            "null",
            // 後ろにゴミ
            "{\"verdict\":\"PASS\"} x",
            "{\"verdict\":\"PASS\"}{\"verdict\":\"PASS\"}",
            // 重複したキー(後勝ちで PASS にさせない)
            r#"{"verdict":"FAIL","verdict":"PASS"}"#,
            // BOM 付き
            "\u{feff}{\"verdict\":\"PASS\"}",
            // findings の型違い
            r#"{"verdict":"PASS","findings":"none"}"#,
        ] {
            assert!(pv(bad).is_err(), "{bad:?}");
        }
        assert!(parse_verdict(&[0xff, 0xfe, 0x00]).is_err());
    }

    // ---- 成果物 ----

    #[test]
    fn outputs_all_present() {
        let d = unique_dir("outputs_ok");
        fs::create_dir_all(d.join("a")).unwrap();
        fs::write(d.join("X.md"), "").unwrap(); // 空でも存在すれば良い
        fs::write(d.join("a/Y.md"), "y").unwrap();
        check_outputs(&d, &["X.md".into(), "a/Y.md".into()]).unwrap();
        check_outputs(&d, &[]).unwrap();
    }

    #[test]
    fn outputs_missing_one_of_many() {
        let d = unique_dir("outputs_missing");
        fs::write(d.join("X.md"), "x").unwrap();
        let e = check_outputs(&d, &["X.md".into(), "Y.md".into(), "Z.md".into()]).unwrap_err();
        assert_eq!(e.len(), 2);
        assert!(
            e[0].starts_with("Y.md") && e[1].starts_with("Z.md"),
            "{e:?}"
        );
    }

    #[test]
    fn outputs_symlinks_and_dirs_rejected() {
        let d = unique_dir("outputs_symlink");
        let outside = d.join("outside");
        fs::create_dir_all(outside.join("sub")).unwrap();
        fs::write(outside.join("secret"), "s").unwrap();
        fs::write(outside.join("sub/f"), "s").unwrap();
        let wt = d.join("wt");
        fs::create_dir_all(wt.join("dir")).unwrap();
        symlink(outside.join("secret"), wt.join("link.md")).unwrap();
        symlink(outside.join("sub"), wt.join("ldir")).unwrap();
        symlink(wt.join("nope"), wt.join("dangling")).unwrap();
        fs::write(wt.join("file"), "f").unwrap();

        for (rel, frag) in [
            ("link.md", "シンボリックリンク"),
            ("ldir/f", "シンボリックリンク"),
            ("dangling", "シンボリックリンク"),
            ("dir", "普通のファイル"),
            ("file/x", "ディレクトリではありません"),
            ("../outside/secret", "不正"),
        ] {
            let e = check_regular_file(&wt, rel).unwrap_err();
            assert!(e.contains(frag), "{rel}: {e}");
        }
    }

    // ---- ゲート ----

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn gates(pairs: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        pairs.iter().map(|(n, c)| (n.to_string(), s(c))).collect()
    }

    fn run(
        d: &Path,
        names: &[&str],
        cmds: &BTreeMap<String, Vec<String>>,
        timeout_ms: u64,
    ) -> Vec<GateResult> {
        run_gates(
            &s(names),
            cmds,
            &[],
            d,
            &d.join("logs"),
            Duration::from_millis(timeout_ms),
            Duration::from_millis(200),
        )
        .unwrap()
    }

    #[test]
    fn gates_run_in_order_and_stop_at_first_failure() {
        let d = unique_dir("gates_order");
        let cmds = gates(&[
            ("a", &["/bin/sh", "-c", "echo a >> order"]),
            ("b", &["/bin/sh", "-c", "echo b >> order; exit 3"]),
            ("c", &["/bin/sh", "-c", "echo c >> order"]),
        ]);
        let r = run(&d, &["a", "b", "c"], &cmds, 5000);
        assert_eq!(r.len(), 2);
        assert!(r[0].passed() && !r[1].passed());
        assert_eq!(r[1].run.outcome, Outcome::Exited(3));
        assert_eq!(fs::read_to_string(d.join("order")).unwrap(), "a\nb\n");
    }

    #[test]
    fn all_gates_pass() {
        let d = unique_dir("gates_pass");
        let cmds = gates(&[("a", &["true"]), ("b", &["true"])]);
        let r = run(&d, &["a", "b"], &cmds, 5000);
        assert_eq!(r.len(), 2);
        assert!(r.iter().all(GateResult::passed));
    }

    #[test]
    fn missing_timeout_signal_all_fail() {
        let d = unique_dir("gates_fail_kinds");
        let cmds = gates(&[
            ("missing", &["/nonexistent/kojo-gate"]),
            ("slow", &["sleep", "100"]),
            ("killed", &["/bin/sh", "-c", "kill -KILL $$"]),
        ]);
        for name in ["missing", "slow", "killed"] {
            let r = run(&d.join(name), &[name], &cmds, 300);
            assert_eq!(r.len(), 1);
            assert!(!r[0].passed(), "{name}: {:?}", r[0].run.outcome);
        }
    }

    #[test]
    fn unknown_gate_is_error() {
        let d = unique_dir("gates_unknown");
        let e = run_gates(
            &s(&["nope"]),
            &gates(&[]),
            &[],
            &d,
            &d.join("logs"),
            Duration::from_secs(1),
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert!(e.contains("nope"));
    }

    #[test]
    fn prefix_is_prepended_with_worktree() {
        let d = unique_dir("gates_prefix");
        // 前置きが {{worktree}} を受け取り、そのあと本来のゲートを実行する
        let prefix = s(&[
            "/bin/sh",
            "-c",
            "echo \"{{worktree}}\" > prefix_seen; exec \"$@\"",
            "prefix",
        ]);
        let cmds = gates(&[("t", &["/bin/sh", "-c", "echo gate > gate_ran"])]);
        let r = run_gates(
            &s(&["t"]),
            &cmds,
            &prefix,
            &d,
            &d.join("logs"),
            Duration::from_secs(5),
            Duration::from_millis(100),
        )
        .unwrap();
        assert!(r[0].passed(), "{:?}", r[0].run.outcome);
        assert_eq!(
            fs::read_to_string(d.join("prefix_seen")).unwrap().trim(),
            d.to_string_lossy()
        );
        assert_eq!(fs::read_to_string(d.join("gate_ran")).unwrap(), "gate\n");
        assert_eq!(r[0].argv[..2], s(&["/bin/sh", "-c"])[..]);
    }

    #[test]
    fn worktree_placeholder_not_replaced_in_gate_args() {
        let a = gate_argv(
            &s(&["p", "{{worktree}}"]),
            &s(&["g", "{{worktree}}"]),
            Path::new("/w"),
        );
        assert_eq!(a, s(&["p", "/w", "g", "{{worktree}}"]));
    }
}
