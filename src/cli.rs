//! 引数の解析(標準ライブラリだけで自前に書く)。

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Init,
    New {
        id: String,
        protocol: String,
        goal: String,
    },
    Run {
        id: String,
    },
    Status {
        id: Option<String>,
        json: bool,
    },
    Approve {
        id: String,
        stage: String,
        by: Option<String>,
        expect: Option<String>,
    },
    Reject {
        id: String,
        stage: String,
        reason: String,
        by: Option<String>,
        expect: Option<String>,
    },
    Log {
        id: String,
    },
    Bench {
        file: String,
    },
    Help,
    Version,
}

pub const USAGE: &str = "\
使い方:
  kojo init                         .kojo/ を作る
  kojo new <task-id> [--protocol <名前>] --goal \"...\"
                                    工程の既定は sbx(AI をサンドボックスで動かす)。
                                    sbx を使わないなら --protocol basic
  kojo run <task-id>                止まるところまで進める
  kojo status [<task-id>] [--json]  状態を表示(--json: 画面用の JSON)
  kojo approve <task-id> <stage> [--by <name>] [--expect <digest>]
  kojo reject  <task-id> <stage> --reason \"...\" [--by <name>] [--expect <digest>]
  kojo log <task-id>                記録帳を表示
  kojo bench <bench.toml>           課題 × 工程を順に実行し、結果を CSV に書く(M9)
  kojo --help | --version

kojo run の終了コード: 0 完了 / 10 承認待ち / 11 エスカレーション・却下 / 1 エラー
";

/// 値を取らないオプション `--名前` を取り除き、あったかどうかを返す。重複や `--名前=値` はエラー。
fn take_flag(args: &[String], name: &str) -> Result<(Vec<String>, bool), String> {
    let flag = format!("--{name}");
    let mut found = false;
    let mut rest = Vec::new();
    for a in args {
        if *a == flag {
            if found {
                return Err(format!("{flag} が2回あります"));
            }
            found = true;
        } else if a.starts_with(&format!("{flag}=")) {
            return Err(format!("{flag} は値を取りません"));
        } else {
            rest.push(a.clone());
        }
    }
    Ok((rest, found))
}

/// 位置引数と `--名前 値` / `--名前=値` 形式のオプションに分ける。
/// `allowed` にないオプションはエラー。同じオプションの重複もエラー。
type Opts = Vec<(String, String)>;

fn split_args(args: &[String], allowed: &[&str]) -> Result<(Vec<String>, Opts), String> {
    let mut positional = Vec::new();
    let mut opts: Opts = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if let Some(body) = a.strip_prefix("--") {
            let (name, value) = match body.split_once('=') {
                Some((n, v)) => (n.to_string(), v.to_string()),
                None => {
                    let v = args
                        .get(i + 1)
                        .ok_or_else(|| format!("オプション --{body} に値がありません"))?;
                    i += 1;
                    (body.to_string(), v.clone())
                }
            };
            if !allowed.contains(&name.as_str()) {
                return Err(format!("知らないオプションです: --{name}"));
            }
            if opts.iter().any(|(n, _)| *n == name) {
                return Err(format!("オプション --{name} が2回指定されています"));
            }
            opts.push((name, value));
        } else if a.starts_with('-') && a.len() > 1 {
            return Err(format!("知らないオプションです: {a}"));
        } else {
            positional.push(a.clone());
        }
        i += 1;
    }
    Ok((positional, opts))
}

fn take_opt(opts: &[(String, String)], name: &str) -> Option<String> {
    opts.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
}

fn nonempty(what: &str, v: String) -> Result<String, String> {
    if v.trim().is_empty() {
        Err(format!("{what} が空です"))
    } else {
        Ok(v)
    }
}

fn expect_positional(
    cmd: &str,
    positional: Vec<String>,
    min: usize,
    max: usize,
) -> Result<Vec<String>, String> {
    if positional.len() < min {
        return Err(format!("{cmd}: 引数が足りません"));
    }
    if positional.len() > max {
        return Err(format!("{cmd}: 余分な引数があります: {}", positional[max]));
    }
    Ok(positional)
}

/// `args` はプログラム名を除いた引数。
pub fn parse(args: &[String]) -> Result<Command, String> {
    let Some((sub, rest)) = args.split_first() else {
        return Err("サブコマンドがありません".into());
    };
    match sub.as_str() {
        "-h" | "--help" | "help" => {
            expect_positional(sub, rest.to_vec(), 0, 0)?;
            Ok(Command::Help)
        }
        "-V" | "--version" => {
            expect_positional(sub, rest.to_vec(), 0, 0)?;
            Ok(Command::Version)
        }
        "init" => {
            let (p, _) = split_args(rest, &[])?;
            expect_positional("init", p, 0, 0)?;
            Ok(Command::Init)
        }
        "new" => {
            let (p, o) = split_args(rest, &["protocol", "goal"])?;
            let p = expect_positional("new", p, 1, 1)?;
            let goal = take_opt(&o, "goal").ok_or("new: --goal が必要です")?;
            let protocol = take_opt(&o, "protocol")
                .unwrap_or_else(|| crate::protocol::DEFAULT_PROTOCOL.into());
            Ok(Command::New {
                id: nonempty("task-id", p[0].clone())?,
                protocol: nonempty("--protocol", protocol)?,
                goal: nonempty("--goal", goal)?,
            })
        }
        "run" | "log" => {
            let (p, _) = split_args(rest, &[])?;
            let p = expect_positional(sub, p, 1, 1)?;
            let id = nonempty("task-id", p[0].clone())?;
            Ok(if sub == "run" {
                Command::Run { id }
            } else {
                Command::Log { id }
            })
        }
        "bench" => {
            let (p, _) = split_args(rest, &[])?;
            let p = expect_positional("bench", p, 1, 1)?;
            Ok(Command::Bench {
                file: nonempty("bench.toml", p[0].clone())?,
            })
        }
        "status" => {
            let (rest, json) = take_flag(rest, "json")?;
            let (p, _) = split_args(&rest, &[])?;
            let p = expect_positional("status", p, 0, 1)?;
            let id = match p.into_iter().next() {
                Some(v) => Some(nonempty("task-id", v)?),
                None => None,
            };
            Ok(Command::Status { id, json })
        }
        "approve" => {
            let (p, o) = split_args(rest, &["by", "expect"])?;
            let p = expect_positional("approve", p, 2, 2)?;
            let expect = match take_opt(&o, "expect") {
                Some(v) => Some(nonempty("--expect", v)?),
                None => None,
            };
            let by = match take_opt(&o, "by") {
                Some(v) => Some(nonempty("--by", v)?),
                None => None,
            };
            Ok(Command::Approve {
                id: nonempty("task-id", p[0].clone())?,
                stage: nonempty("stage", p[1].clone())?,
                by,
                expect,
            })
        }
        "reject" => {
            let (p, o) = split_args(rest, &["reason", "by", "expect"])?;
            let p = expect_positional("reject", p, 2, 2)?;
            let expect = match take_opt(&o, "expect") {
                Some(v) => Some(nonempty("--expect", v)?),
                None => None,
            };
            let reason = take_opt(&o, "reason").ok_or("reject: --reason が必要です")?;
            let by = match take_opt(&o, "by") {
                Some(v) => Some(nonempty("--by", v)?),
                None => None,
            };
            Ok(Command::Reject {
                id: nonempty("task-id", p[0].clone())?,
                stage: nonempty("stage", p[1].clone())?,
                reason: nonempty("--reason", reason)?,
                by,
                expect,
            })
        }
        other => Err(format!("知らないサブコマンドです: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &[&str]) -> Result<Command, String> {
        parse(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn empty_is_error() {
        assert!(p(&[]).is_err());
    }

    #[test]
    fn help_and_version() {
        assert_eq!(p(&["--help"]), Ok(Command::Help));
        assert_eq!(p(&["-h"]), Ok(Command::Help));
        assert_eq!(p(&["--version"]), Ok(Command::Version));
        assert!(p(&["--help", "x"]).is_err());
    }

    #[test]
    fn init() {
        assert_eq!(p(&["init"]), Ok(Command::Init));
        assert!(p(&["init", "extra"]).is_err());
        assert!(p(&["init", "--force"]).is_err());
    }

    #[test]
    fn new_ok_both_forms() {
        let want = Command::New {
            id: "0001".into(),
            protocol: "sbx".into(),
            goal: "do it".into(),
        };
        assert_eq!(p(&["new", "0001", "--goal", "do it"]), Ok(want.clone()));
        assert_eq!(p(&["new", "0001", "--goal=do it"]), Ok(want.clone()));
        assert_eq!(p(&["new", "--goal", "do it", "0001"]), Ok(want));
        assert_eq!(
            p(&["new", "0001", "--protocol=x", "--goal", "g"]),
            Ok(Command::New {
                id: "0001".into(),
                protocol: "x".into(),
                goal: "g".into()
            })
        );
    }

    #[test]
    fn new_value_with_equals_sign() {
        assert_eq!(
            p(&["new", "1", "--goal=a=b"]),
            Ok(Command::New {
                id: "1".into(),
                protocol: "sbx".into(),
                goal: "a=b".into()
            })
        );
    }

    #[test]
    fn new_errors() {
        assert!(p(&["new", "0001"]).is_err(), "--goal 欠落");
        assert!(p(&["new", "--goal", "g"]).is_err(), "id 欠落");
        assert!(p(&["new", "a", "b", "--goal", "g"]).is_err(), "余分");
        assert!(p(&["new", "a", "--goal"]).is_err(), "値なし");
        assert!(
            p(&["new", "a", "--goal", "g", "--goal", "h"]).is_err(),
            "重複"
        );
        assert!(p(&["new", "a", "--goal", "g", "--bogus", "x"]).is_err());
        assert!(p(&["new", "", "--goal", "g"]).is_err(), "空 id");
        assert!(p(&["new", "  ", "--goal", "g"]).is_err(), "空白 id");
        assert!(p(&["new", "a", "--goal="]).is_err(), "空 goal");
        assert!(p(&["new", "a", "--goal", "g", "--protocol="]).is_err());
        assert!(p(&["new", "a", "-g", "x"]).is_err(), "短いオプション");
    }

    #[test]
    fn run_log_status() {
        assert_eq!(p(&["run", "t"]), Ok(Command::Run { id: "t".into() }));
        assert_eq!(p(&["log", "t"]), Ok(Command::Log { id: "t".into() }));
        assert!(p(&["run"]).is_err());
        assert!(p(&["run", "a", "b"]).is_err());
        assert!(p(&["log", ""]).is_err());
        assert_eq!(
            p(&["bench", "b.toml"]),
            Ok(Command::Bench {
                file: "b.toml".into()
            })
        );
        assert!(p(&["bench"]).is_err());
        assert!(p(&["bench", "a", "b"]).is_err());
        assert_eq!(
            p(&["status"]),
            Ok(Command::Status {
                id: None,
                json: false
            })
        );
        assert_eq!(
            p(&["status", "t"]),
            Ok(Command::Status {
                id: Some("t".into()),
                json: false
            })
        );
        assert!(p(&["status", "a", "b"]).is_err());
        // --json は前後どちらでもよい。値は取らない、重複は不可
        for args in [&["status", "--json", "t"][..], &["status", "t", "--json"]] {
            assert_eq!(
                p(args),
                Ok(Command::Status {
                    id: Some("t".into()),
                    json: true
                })
            );
        }
        assert_eq!(
            p(&["status", "--json"]),
            Ok(Command::Status {
                id: None,
                json: true
            })
        );
        assert!(p(&["status", "--json", "--json"]).is_err());
        assert!(p(&["status", "--json=1"]).is_err());
        assert!(p(&["run", "t", "--json"]).is_err());
    }

    #[test]
    fn approve_reject() {
        assert_eq!(
            p(&["approve", "t", "spec"]),
            Ok(Command::Approve {
                id: "t".into(),
                stage: "spec".into(),
                by: None,
                expect: None
            })
        );
        assert_eq!(
            p(&["approve", "t", "spec", "--by=alice"]),
            Ok(Command::Approve {
                id: "t".into(),
                stage: "spec".into(),
                by: Some("alice".into()),
                expect: None
            })
        );
        assert_eq!(
            p(&["approve", "t", "spec", "--expect=d1"]),
            Ok(Command::Approve {
                id: "t".into(),
                stage: "spec".into(),
                by: None,
                expect: Some("d1".into())
            })
        );
        assert!(p(&["approve", "t", "spec", "--expect="]).is_err());
        assert!(p(&["approve", "t"]).is_err());
        assert!(p(&["approve", "t", "s", "x"]).is_err());
        assert!(p(&["approve", "t", "s", "--reason", "x"]).is_err());
        assert_eq!(
            p(&["reject", "t", "spec", "--reason", "no"]),
            Ok(Command::Reject {
                id: "t".into(),
                stage: "spec".into(),
                reason: "no".into(),
                by: None,
                expect: None
            })
        );
        assert_eq!(
            p(&[
                "reject",
                "t",
                "spec",
                "--reason=no",
                "--by",
                "bob",
                "--expect",
                "abc"
            ]),
            Ok(Command::Reject {
                id: "t".into(),
                stage: "spec".into(),
                reason: "no".into(),
                by: Some("bob".into()),
                expect: Some("abc".into())
            })
        );
        assert!(p(&["reject", "t", "spec"]).is_err(), "--reason 欠落");
        assert!(p(&["reject", "t", "spec", "--reason", " "]).is_err());
    }

    #[test]
    fn unknown_subcommand() {
        assert!(p(&["deploy"]).is_err());
        assert!(p(&["--bogus"]).is_err());
    }
}
