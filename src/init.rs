//! `kojo init`: 対象リポジトリの直下に `.kojo/` を作る。
//! 既存のファイルは決して上書きしない(何度実行しても同じ結果になる)。

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const GITIGNORE: &str = "*\n";

pub const PROJECT_TOML: &str = r#"# kojo プロジェクト設定(言語・プロジェクトごとに違う部分だけを書く)

# ゲート: 工程定義から名前で参照される。終了コード 0 のときだけ合格。
[gates]
# --- Rust のプロジェクトの例 ---
# build = ["cargo", "build", "--offline"]
# test  = ["cargo", "test", "--offline"]
# lint  = ["cargo", "clippy", "--offline", "--", "-D", "warnings"]
# --- Android のプロジェクトの例 ---
# build = ["./gradlew", "assembleDebug", "--offline"]
# test  = ["./gradlew", "testDebugUnitTest", "--offline"]

# 以下はトップレベルの設定。[gates] より前に書くこと(TOML の決まり)。
# 下のように書く場合は、ファイルの先頭に移動してください。
#
# AI が書いてよい場所(worktree からの相対パス)
# writable = ["src/", "tests/"]
#
# ゲートを隔離環境で動かすときの前置き。空なら隔離なし。
# {{worktree}} は worktree の絶対パスに置き換える。
# gate_prefix = ["podman", "run", "--rm", "--network", "none", "-v", "{{worktree}}:/work", "-w", "/work", "rust:latest"]
"#;

/// カレントディレクトリが属する git リポジトリの最上位を返す。
pub fn repo_root() -> Result<PathBuf, String> {
    let out = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| format!("git を起動できません: {e}"))?;
    if !out.status.success() {
        return Err("git リポジトリの中で実行してください".into());
    }
    let s = String::from_utf8(out.stdout)
        .map_err(|_| "git rev-parse の出力が UTF-8 ではありません".to_string())?;
    let s = s.trim_end_matches(['\n', '\r']);
    if s.is_empty() {
        return Err("git リポジトリの最上位を取得できません".into());
    }
    Ok(PathBuf::from(s))
}

pub fn run() -> Result<(), String> {
    let root = repo_root()?;
    init_at(&root)
}

pub fn init_at(root: &Path) -> Result<(), String> {
    let kojo = root.join(".kojo");
    for dir in [kojo.clone(), kojo.join("protocols"), kojo.join("tasks")] {
        fs::create_dir_all(&dir).map_err(|e| format!("{} を作れません: {e}", dir.display()))?;
    }
    write_new(&kojo.join(".gitignore"), GITIGNORE)?;
    write_new(&kojo.join("project.toml"), PROJECT_TOML)?;
    println!("{} を用意しました", kojo.display());
    Ok(())
}

/// ファイルが無いときだけ作って書く。あれば何もしない。
fn write_new(path: &Path, content: &str) -> Result<(), String> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => {
            f.write_all(content.as_bytes())
                .map_err(|e| format!("{} に書けません: {e}", path.display()))?;
            println!("作成: {}", path.display());
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            println!("既存: {}(スキップ)", path.display());
            Ok(())
        }
        Err(e) => Err(format!("{} を作れません: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_is_valid_toml() {
        let v: toml::Table = toml::from_str(PROJECT_TOML).expect("雛形が TOML として読めること");
        assert!(v.get("gates").is_some());
    }
}
