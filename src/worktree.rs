//! git worktree の作成(§4.1)。
//!
//! 置き場所: `~/.local/share/kojo/worktrees/<リポジトリ名>-<短いハッシュ>/<task-id>/`
//! リポジトリの外に作る(中に作ると未追跡ファイルとして見え、ビルドツールが誤って読むことがある)。
//! 自動では消さない。

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn branch_name(task_id: &str) -> String {
    format!("kojo/{task_id}")
}

/// このリポジトリ用の worktree の親ディレクトリ。
pub fn base_dir(repo_root: &Path, home: &Path) -> Result<PathBuf, String> {
    let name: String = repo_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "repo".into())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let hash = hash_bytes(repo_root.to_string_lossy().as_bytes())?;
    Ok(home
        .join(".local/share/kojo/worktrees")
        .join(format!("{name}-{}", &hash[..8])))
}

pub fn worktree_path(repo_root: &Path, home: &Path, task_id: &str) -> Result<PathBuf, String> {
    Ok(base_dir(repo_root, home)?.join(task_id))
}

/// `git worktree add -b kojo/<task-id> <path> HEAD`。既にあればエラー。
/// 戻り値: (worktree のパス, ブランチ名, 元にしたコミットの ID)。
pub fn create(
    repo_root: &Path,
    home: &Path,
    task_id: &str,
) -> Result<(PathBuf, String, String), String> {
    let path = worktree_path(repo_root, home, task_id)?;
    if path.exists() {
        return Err(format!("worktree {} が既にあります", path.display()));
    }
    let head = git(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
    )?;
    if !head.status.success() {
        return Err("リポジトリにコミットが1つもありません(worktree を作れません)".into());
    }
    let base = String::from_utf8_lossy(&head.stdout).trim().to_string();
    if base.len() < 40 || !base.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("HEAD のコミット ID を読めません: {base:?}"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("{} を作れません: {e}", parent.display()))?;
    }
    let branch = branch_name(task_id);
    let out = git(
        repo_root,
        &[
            "worktree",
            "add",
            "-b",
            &branch,
            &path.to_string_lossy(),
            &base,
        ],
    )?;
    if !out.status.success() {
        return Err(format!(
            "git worktree add に失敗しました: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok((path, branch, base))
}

/// worktree の管理ディレクトリ(本体の `.git/worktrees/<名前>`)を、本体のリポジトリ側から探す。
///
/// worktree の中の `.git` ファイルは AI が書き換えられる。偽のリポジトリを指すように変えられると、
/// その config(`core.fsmonitor` など)に書かれたコマンドを、git がサンドボックスの外で実行してしまう。
/// そこで `.git` は読まず、本体側の `worktrees/*/gitdir`(AI の手が届かない)から逆にたどる。
pub fn admin_dir(repo_root: &Path, worktree: &Path) -> Result<PathBuf, String> {
    let out = git(
        repo_root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )?;
    if !out.status.success() {
        return Err(format!(
            "{} の git ディレクトリを調べられません: {}",
            repo_root.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let common = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let want = fs::canonicalize(worktree)
        .map_err(|e| format!("worktree {} を調べられません: {e}", worktree.display()))?;
    let dir = common.join("worktrees");
    let entries = fs::read_dir(&dir).map_err(|e| format!("{} を読めません: {e}", dir.display()))?;
    for e in entries.flatten() {
        let Ok(text) = fs::read_to_string(e.path().join("gitdir")) else {
            continue;
        };
        // 中身は "<worktree>/.git"
        let p = PathBuf::from(text.trim());
        if p.parent().and_then(|d| fs::canonicalize(d).ok()).as_ref() == Some(&want) {
            return Ok(e.path());
        }
    }
    Err(format!(
        "worktree {} の管理情報が、本体のリポジトリ({})に見つかりません",
        worktree.display(),
        dir.display()
    ))
}

/// worktree の `.git` が、`git_dir` を指したままか(AI に差し替えられていないか)。
/// `.git` がディレクトリならそれ自体が `git_dir`、ファイルなら `gitdir: <git_dir>` であること。
pub fn check_git_link(worktree: &Path, git_dir: &Path) -> Result<(), String> {
    let link = worktree.join(".git");
    let bad = |why: &str| {
        Err(format!(
            "worktree の .git が書き換えられています({why})。git に偽のリポジトリを読ませて、\
             その設定のコマンドを実行させる手口の疑いがあります。worktree を git で開く前に確かめてください"
        ))
    };
    let want = fs::canonicalize(git_dir)
        .map_err(|e| format!("{} を調べられません: {e}", git_dir.display()))?;
    let meta = match fs::symlink_metadata(&link) {
        Ok(m) => m,
        Err(_) => return bad("ありません"),
    };
    let target = if meta.file_type().is_symlink() {
        return bad("シンボリックリンクです");
    } else if meta.is_dir() {
        link.clone()
    } else if meta.is_file() {
        let text = fs::read_to_string(&link).unwrap_or_default();
        let Some(rest) = text.strip_prefix("gitdir:") else {
            return bad("gitdir: で始まりません");
        };
        if text.trim_end().lines().count() != 1 {
            return bad("2行以上あります");
        }
        worktree.join(rest.trim())
    } else {
        return bad("普通のファイルではありません");
    };
    match fs::canonicalize(&target) {
        Ok(t) if t == want => Ok(()),
        _ => bad(&format!("{} を指しています", target.display())),
    }
}

/// worktree に対して git を実行するコマンド。worktree の `.git` は読ませず、
/// 管理ディレクトリを直接指定する([`admin_dir`] を参照)。念のため fsmonitor も切る。
fn wt_git(worktree: &Path, git_dir: &Path) -> Command {
    let mut c = Command::new("git");
    c.arg(format!("--git-dir={}", git_dir.display()))
        .arg(format!("--work-tree={}", worktree.display()))
        .args(["-c", "core.fsmonitor=false"])
        .current_dir(worktree)
        .stdin(Stdio::null());
    c
}

/// worktree の中の変更(コミットされていないもの)をすべてコミットし、コミットの ID を返す。
/// 変更が無くても空のコミットを作る(段階の境目を履歴に残すため)。
/// フックは実行しない(フックが AI の書いたコードを動かすことがあるため)。
pub fn commit_all(worktree: &Path, git_dir: &Path, message: &str) -> Result<String, String> {
    let base = [
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "user.name=kojo",
        "-c",
        "user.email=kojo@localhost",
        "-c",
        "commit.gpgsign=false",
    ];
    let run = |extra: &[&str]| -> Result<(), String> {
        let args: Vec<&str> = base.iter().chain(extra).copied().collect();
        // 作者・コミッターは環境変数より優先して kojo にする(AI の作業だと分かるように)
        let out = wt_git(worktree, git_dir)
            .args(&args)
            .env("GIT_AUTHOR_NAME", "kojo")
            .env("GIT_AUTHOR_EMAIL", "kojo@localhost")
            .env("GIT_COMMITTER_NAME", "kojo")
            .env("GIT_COMMITTER_EMAIL", "kojo@localhost")
            .output()
            .map_err(|e| format!("git を起動できません: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "git {} に失敗しました: {}",
                extra.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    };
    run(&["add", "-A"])?;
    run(&[
        "commit",
        "-q",
        "--no-verify",
        "--allow-empty",
        "-m",
        message,
    ])?;
    let out = wt_git(worktree, git_dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .map_err(|e| format!("git を起動できません: {e}"))?;
    parse_hash(out)
}

/// コミットされていない変更のあるパス(未追跡を含む。名前の変更は両方)。
pub fn changed_paths(worktree: &Path, git_dir: &Path) -> Result<Vec<String>, String> {
    let out = wt_git(worktree, git_dir)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()
        .map_err(|e| format!("git を起動できません: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git status に失敗しました: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut paths = Vec::new();
    let mut tokens = text.split('\0').filter(|t| !t.is_empty());
    while let Some(t) = tokens.next() {
        if t.len() < 4 {
            return Err(format!("git status の出力を読めません: {t:?}"));
        }
        let (status, path) = (&t[..2], &t[3..]);
        paths.push(path.to_string());
        if (status.starts_with('R') || status.starts_with('C'))
            && let Some(orig) = tokens.next()
        {
            paths.push(orig.to_string());
        }
    }
    Ok(paths)
}

/// worktree の、コミットから変わっているファイル(`.gitignore` されたものを除く)の中身の記録。
/// パス → 中身のハッシュ(シンボリックリンクはリンク先、消えたものは "deleted")。
/// ゲートの前後で比べ、ゲートで動いたコードが worktree を書き換えていないか確かめるのに使う。
pub fn snapshot(worktree: &Path, git_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut m = BTreeMap::new();
    for p in changed_paths(worktree, git_dir)? {
        let full = worktree.join(&p);
        let v = match fs::symlink_metadata(&full) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "deleted".to_string(),
            Err(e) => return Err(format!("{} を調べられません: {e}", full.display())),
            Ok(md) if md.file_type().is_symlink() => {
                let t = fs::read_link(&full)
                    .map_err(|e| format!("{} を読めません: {e}", full.display()))?;
                format!("link:{}", t.display())
            }
            Ok(md) if md.is_file() => {
                let bytes =
                    fs::read(&full).map_err(|e| format!("{} を読めません: {e}", full.display()))?;
                format!("file:{}", hash_bytes(&bytes)?)
            }
            Ok(_) => "other".to_string(),
        };
        m.insert(p, v);
    }
    Ok(m)
}

/// 2つの記録で違うパス(名前順)。
pub fn snapshot_diff(a: &BTreeMap<String, String>, b: &BTreeMap<String, String>) -> Vec<String> {
    let keys: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    keys.into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .cloned()
        .collect()
}

/// `path` が `writable` のどれかの下にあるか。
pub fn is_writable(path: &str, writable: &[String]) -> bool {
    if path.is_empty() {
        return false;
    }
    writable.iter().any(|entry| {
        let dir_only = entry.ends_with('/');
        let w = entry.trim_start_matches("./").trim_end_matches('/');
        // "." は worktree 全体
        if w == "." || w.is_empty() {
            return w == ".";
        }
        // "src/" のように / で終わるものはディレクトリ: その下だけ。
        // "README.md" のように / が無いものは、そのパス自体とその下。
        path.starts_with(&format!("{w}/")) || (!dir_only && path == w)
    })
}

/// worktree の中で、paths に当たるファイル(追跡されているもの + .gitignore されていない未追跡のもの)。
/// パスは文字どおりに扱う(`:` で始まる git の特別な指定として解釈させない)。並びは名前順。
pub fn list_files(
    worktree: &Path,
    git_dir: &Path,
    paths: &[String],
) -> Result<Vec<String>, String> {
    let mut args = vec!["ls-files", "-z", "-c", "-o", "--exclude-standard", "--"];
    args.extend(paths.iter().map(String::as_str));
    let out = wt_git(worktree, git_dir)
        .arg("--literal-pathspecs")
        .args(&args)
        .output()
        .map_err(|e| format!("git を起動できません: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files に失敗しました: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut files: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    files.sort();
    files.dedup();
    Ok(files)
}

fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git を起動できません: {e}"))
}

/// `git hash-object <file>`
pub fn hash_file(path: &Path) -> Result<String, String> {
    let out = Command::new("git")
        .arg("hash-object")
        .arg("--")
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("git を起動できません: {e}"))?;
    parse_hash(out)
}

/// `git hash-object --stdin`
pub fn hash_bytes(bytes: &[u8]) -> Result<String, String> {
    let mut child = Command::new("git")
        .args(["hash-object", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git を起動できません: {e}"))?;
    child
        .stdin
        .take()
        .ok_or("git の標準入力を開けません")?
        .write_all(bytes)
        .map_err(|e| format!("git に書けません: {e}"))?;
    parse_hash(
        child
            .wait_with_output()
            .map_err(|e| format!("git hash-object: {e}"))?,
    )
}

fn parse_hash(out: std::process::Output) -> Result<String, String> {
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || s.len() < 40 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!(
            "git hash-object に失敗しました: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique_dir;

    #[test]
    fn hashes_match_git() {
        // "hello\n" の blob ハッシュ(git の既知の値)
        assert_eq!(
            hash_bytes(b"hello\n").unwrap(),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        let d = unique_dir("hash_file");
        std::fs::write(d.join("f"), "hello\n").unwrap();
        assert_eq!(
            hash_file(&d.join("f")).unwrap(),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        assert!(hash_file(&d.join("missing")).is_err());
    }

    #[test]
    fn writable_prefixes() {
        let w = vec!["src/".to_string(), "tests".to_string()];
        for ok in ["src/lib.rs", "src/a/b.rs", "tests", "tests/x.rs"] {
            assert!(is_writable(ok, &w), "{ok}");
        }
        for bad in ["srcx/lib.rs", "Cargo.toml", "testsuite/x", "", "sr", "src"] {
            assert!(!is_writable(bad, &w), "{bad}");
        }
        assert!(!is_writable("a", &[]));
    }

    #[test]
    fn changed_paths_and_commit() {
        let d = unique_dir("wt_changes");
        let g = |args: &[&str]| {
            let o = Command::new("git")
                .arg("-C")
                .arg(&d)
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        };
        g(&["init", "-q"]);
        let gd = d.join(".git");
        std::fs::write(d.join("a"), "1").unwrap();
        std::fs::write(d.join("old"), "o").unwrap();
        let c1 = commit_all(&d, &gd, "first").unwrap();
        assert_eq!(c1.len(), 40);
        assert!(changed_paths(&d, &gd).unwrap().is_empty());
        std::fs::write(d.join("a"), "2").unwrap();
        std::fs::create_dir_all(d.join("n e w")).unwrap();
        std::fs::write(d.join("n e w/f"), "x").unwrap();
        g(&["mv", "old", "renamed"]);
        let mut p = changed_paths(&d, &gd).unwrap();
        p.sort();
        assert_eq!(p, ["a", "n e w/f", "old", "renamed"]);
        let c2 = commit_all(&d, &gd, "second").unwrap();
        assert_ne!(c1, c2);
        // 変更が無くても段階の境目のコミットを作る
        let c3 = commit_all(&d, &gd, "empty").unwrap();
        assert_ne!(c2, c3);
    }

    #[test]
    fn base_dir_is_per_repo() {
        let home = Path::new("/h");
        let a = base_dir(Path::new("/x/my repo"), home).unwrap();
        let b = base_dir(Path::new("/y/my repo"), home).unwrap();
        assert_ne!(a, b);
        assert!(a.starts_with("/h/.local/share/kojo/worktrees"));
        assert!(
            a.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("my_repo-")
        );
    }
}
