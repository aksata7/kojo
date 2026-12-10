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
# ゲートを隔離環境で動かすときの前置き。空なら隔離なし(AI の書いたコードが、この PC で直接動く)。
# {{worktree}} は worktree の絶対パスに置き換える。docker の例(詳しくは docs/gates.md):
# gate_prefix = ["docker", "run", "--rm", "-i", "--pull=never", "--network", "none",
#   "--user", "1000:1000", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
#   "-v", "{{worktree}}:/work:ro", "-w", "/work", "--tmpfs", "/tmp:exec", "-e", "HOME=/tmp",
#   "<言語のイメージ>"]
"#;

/// Rust のプロジェクト(最上位に Cargo.toml がある)で `kojo init` が書く設定。
/// ゲートは docker の中で動かす(docs/gates.md の §2 と同じ)。`__USER__` は init のときに `uid:gid` に置き換える。
pub const RUST_IMAGE: &str = "rust:1.92-slim";

const RUST_PROJECT_TOML: &str = r#"# kojo プロジェクト設定(kojo init が Rust 用に書いたもの)
#
# ゲート(build・test。AI の書いたコードを動かすところ)は、docker の中で隔離して動かします。
#   - 最初に 1 回: docker pull __IMAGE__
#   - 中はネットが無いので、依存のクレートがあれば先にキャッシュへ(docs/gates.md の 1)
#   - 隔離をやめるなら: gate_prefix = []  (AI の書いたコードが、この PC で直接動きます)

# AI が書いてよい場所(worktree からの相対パス。工程の成果物 SPEC.md などは別に許される)
writable = ["src/", "tests/"]

# ゲートの前置き。{{worktree}} は worktree の絶対パスに置き換わる
gate_prefix = ["docker", "run", "--rm", "-i", "--pull=never", "--network", "none",
  "--user", "__USER__", "--cap-drop", "ALL", "--security-opt", "no-new-privileges",
  "--pids-limit", "512", "--memory", "4g",
  "-v", "{{worktree}}:/work:ro", "-w", "/work",
  "--tmpfs", "/tmp:exec",
  "-e", "HOME=/tmp", "-e", "CARGO_HOME=/tmp/cargo", "-e", "CARGO_TARGET_DIR=/tmp/target",
  "-v", "kojo-cargo-registry:/tmp/cargo/registry:ro",
  "__IMAGE__"]

# ゲート: 工程定義から名前で参照される。終了コード 0 のときだけ合格。
# build は clippy(コンパイル + よくない書き方の検査。tests/ も含む)。clippy の標準の警告が 1 つでもあれば不合格。
# もっと厳しくするなら Cargo.toml の [lints.clippy] に書く(AI は Cargo.toml を書き換えられない)
[gates]
build = ["cargo", "clippy", "--offline", "--locked", "--all-targets", "--", "-D", "warnings"]
test  = ["cargo", "test", "--offline", "--locked"]
"#;

/// `id -u` / `id -g` の値。
fn id_of(flag: &str) -> Result<String, String> {
    let out = Command::new("id")
        .arg(flag)
        .output()
        .map_err(|e| format!("id を起動できません: {e}"))?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("id {flag} の値を取得できません"));
    }
    Ok(s)
}

/// Rust 用の設定に、ユーザー ID とイメージを入れる。
pub fn rust_project_toml(uid_gid: &str) -> String {
    RUST_PROJECT_TOML
        .replace("__USER__", uid_gid)
        .replace("__IMAGE__", RUST_IMAGE)
}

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
    let project = kojo.join("project.toml");
    if root.join("Cargo.toml").is_file() && !project.exists() {
        let user = format!("{}:{}", id_of("-u")?, id_of("-g")?);
        if write_new(&project, &rust_project_toml(&user))? {
            println!(
                "  Rust 用に設定しました。ゲートは docker({RUST_IMAGE})の中で隔離して動かします\n  \
                 最初に 1 回: docker pull {RUST_IMAGE}"
            );
        }
    } else {
        write_new(&project, PROJECT_TOML)?;
    }
    println!("{} を用意しました", kojo.display());
    Ok(())
}

/// ファイルが無いときだけ作って書く(作ったら true)。あれば何もしない。
fn write_new(path: &Path, content: &str) -> Result<bool, String> {
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut f) => {
            f.write_all(content.as_bytes())
                .map_err(|e| format!("{} に書けません: {e}", path.display()))?;
            println!("作成: {}", path.display());
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            println!("既存: {}(スキップ)", path.display());
            Ok(false)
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

    #[test]
    fn rust_template_isolates_gates_in_docker() {
        let text = rust_project_toml("1234:5678");
        assert!(!text.contains("__"), "置き換え忘れ: {text}");
        let p = crate::project::Project::parse(&text).expect("Rust 用の設定が読めること");
        let pre = &p.gate_prefix;
        assert_eq!(pre.first().map(String::as_str), Some("docker"));
        assert_eq!(pre.last().map(String::as_str), Some(RUST_IMAGE));
        for w in [
            ["--network", "none"],
            ["--user", "1234:5678"],
            ["-v", "{{worktree}}:/work:ro"],
        ] {
            assert!(pre.windows(2).any(|x| x == w), "{w:?} がない: {pre:?}");
        }
        assert!(pre.iter().any(|a| a == "--pull=never"));
        assert_eq!(
            p.gates.get("test").unwrap(),
            &["cargo", "test", "--offline", "--locked"].map(String::from)
        );
        assert_eq!(p.gates.get("build").unwrap()[..2], ["cargo", "clippy"]);
        assert!(
            p.gates
                .get("build")
                .unwrap()
                .ends_with(&["-D".into(), "warnings".into()])
        );
        assert!(p.writable.iter().any(|w| w == "src/"));
    }
}
