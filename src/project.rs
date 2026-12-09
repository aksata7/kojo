//! プロジェクト設定(.kojo/project.toml)の読み込みと検証(§5.2)。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::Deserialize;

use crate::protocol::{check_ident, check_rel_path};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    /// ゲート名 → 実行するコマンド(argv)。
    #[serde(default)]
    pub gates: BTreeMap<String, Vec<String>>,
    /// AI が書いてよい場所(worktree からの相対パス)。
    #[serde(default)]
    pub writable: Vec<String>,
    /// ゲートの前に付けるコマンド(隔離環境用)。空なら隔離なし。
    #[serde(default)]
    pub gate_prefix: Vec<String>,
}

impl Project {
    /// TOML の文字列から読み込み、検証する。
    pub fn parse(text: &str) -> Result<Project, String> {
        let p: Project =
            toml::from_str(text).map_err(|e| format!("project.toml を読めません: {e}"))?;
        p.validate()?;
        Ok(p)
    }

    /// `<repo>/.kojo/project.toml` を読む。
    pub fn load(repo_root: &Path) -> Result<Project, String> {
        let path = repo_root.join(".kojo").join("project.toml");
        let text = fs::read_to_string(&path).map_err(|e| {
            format!(
                "{} を読めません: {e}(`kojo init` を実行しましたか?)",
                path.display()
            )
        })?;
        Project::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// 問題をすべて集めて、1つでもあればエラーにする。
    pub fn validate(&self) -> Result<(), String> {
        let mut errs = Vec::new();
        for (name, cmd) in &self.gates {
            if let Err(e) = check_ident(name) {
                errs.push(format!("ゲート名 {name:?}: {e}"));
            }
            check_argv(&format!("ゲート {name:?}"), cmd, &mut errs);
        }
        for w in &self.writable {
            if let Err(e) = check_rel_path(w) {
                errs.push(format!("writable {w:?}: {e}"));
            }
        }
        if !self.gate_prefix.is_empty() {
            check_argv("gate_prefix", &self.gate_prefix, &mut errs);
        }
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("\n"))
        }
    }
}

/// コマンド(argv)は空でなく、プログラム名が空白だけでないこと。
pub fn check_argv(what: &str, argv: &[String], errs: &mut Vec<String>) {
    match argv.first() {
        None => errs.push(format!("{what}: コマンドが空です")),
        Some(p) if p.trim().is_empty() => errs.push(format!("{what}: プログラム名が空です")),
        Some(p) if p.trim() != p => {
            errs.push(format!("{what}: プログラム名 {p:?} の前後に空白があります"))
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_example() {
        let p = Project::parse(
            r#"
writable = ["src/", "tests/"]
gate_prefix = []
[gates]
build = ["cargo", "build", "--offline"]
test  = ["cargo", "test", "--offline"]
lint  = ["cargo", "clippy", "--offline", "--", "-D", "warnings"]
"#,
        )
        .unwrap();
        assert_eq!(p.gates.len(), 3);
        assert_eq!(p.gates["test"], ["cargo", "test", "--offline"]);
        assert_eq!(p.writable, ["src/", "tests/"]);
        assert!(p.gate_prefix.is_empty());
    }

    #[test]
    fn crlf_and_no_trailing_newline() {
        let p = Project::parse(
            "writable = [\"app/src/\"]\r\n[gates]\r\nbuild = [\"./gradlew\", \"assembleDebug\"]",
        )
        .unwrap();
        assert_eq!(p.gates["build"], ["./gradlew", "assembleDebug"]);
        assert_eq!(p.writable, ["app/src/"]);
    }

    #[test]
    fn empty_file_is_ok() {
        let p = Project::parse("").unwrap();
        assert!(p.gates.is_empty() && p.writable.is_empty());
    }

    #[test]
    fn init_template_is_valid() {
        Project::parse(crate::init::PROJECT_TOML).unwrap();
    }

    fn err(text: &str) -> String {
        Project::parse(text).expect_err(text)
    }

    #[test]
    fn invalid() {
        // 知らないキー(綴りの誤り)は受け付けない
        assert!(err("writeable = []").contains("writeable"));
        assert!(err("[gates]\nbuild = []").contains("コマンドが空"));
        assert!(err("[gates]\nbuild = [\"\"]").contains("プログラム名が空"));
        assert!(err("[gates]\nbuild = [\" cargo\"]").contains("空白"));
        assert!(err("[gates]\nbuild = \"cargo build\"").contains("project.toml を読めません"));
        assert!(err("[gates]\n\"a/b\" = [\"x\"]").contains("a/b"));
        assert!(err("gate_prefix = [\"\"]").contains("gate_prefix"));
        assert!(err("writable = [\"/etc\"]").contains("/etc"));
        assert!(err("writable = [\"../x\"]").contains("../x"));
        assert!(err("writable = [\"src/../../x\"]").contains("src/../../x"));
        assert!(err("writable = [\"\"]").contains("writable"));
        assert!(err("[gates]\nbuild = [\"x\"]\n[gates]\ntest = [\"y\"]").contains("読めません"));
    }

    #[test]
    fn multiple_errors_are_all_reported() {
        let e = err("writable = [\"/a\", \"../b\"]\n[gates]\nx = []\ny = [\"\"]");
        for frag in ["/a", "../b", "\"x\"", "\"y\""] {
            assert!(e.contains(frag), "{frag} が無い: {e}");
        }
    }

    #[test]
    fn load_missing_file_mentions_init() {
        let dir = crate::testutil::unique_dir("project_missing");
        let e = Project::load(&dir).unwrap_err();
        assert!(e.contains("kojo init"), "{e}");
    }

    #[test]
    fn load_from_repo() {
        let dir = crate::testutil::unique_dir("project_load");
        fs::create_dir_all(dir.join(".kojo")).unwrap();
        fs::write(
            dir.join(".kojo/project.toml"),
            "[gates]\ntest = [\"true\"]\n",
        )
        .unwrap();
        assert_eq!(Project::load(&dir).unwrap().gates["test"], ["true"]);
    }
}
