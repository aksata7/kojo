//! ローカル AI の出力をファイルに書く(§6.5)。
//!
//! AI の出力 `{"files": [{"path": "...", "content": "..."}]}` を、書く前にすべて検査する。
//! 1つでも不正なら、何も書かずに Err を返す(その試行は失敗になる)。
//!
//! 拒否するもの:
//! - 空のパス、絶対パス、`..` を含むパス、`.` や空の要素(`a//b`)、`\` や NUL を含むパス
//! - `.git` という名前の要素を含むパス
//! - `writable` のどれの下でもないパス(`writable` が空なら、すべて拒否)
//! - 書き込み先、またはその途中のディレクトリがシンボリックリンクのもの
//! - 途中がディレクトリでないもの、書き込み先がディレクトリのもの
//! - 同じパスの重複

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::worktree::is_writable;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileOut {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FilesOut {
    pub files: Vec<FileOut>,
}

/// AI に返させる JSON の形(llama-server の response_format に渡す)。
pub fn files_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "properties": {
            "files": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "content": {"type": "string"}
                    },
                    "required": ["path", "content"],
                    "additionalProperties": false
                }
            }
        },
        "required": ["files"],
        "additionalProperties": false
    })
}

/// AI の出力(文字列)を読む。形が違えば Err。
pub fn parse_files(text: &str) -> Result<FilesOut, String> {
    serde_json::from_str(text)
        .map_err(|e| format!("AI の出力が決まった形の JSON ではありません: {e}"))
}

/// 1つのパスを検査し、書き込み先の絶対パスを返す。
pub fn check_path(worktree: &Path, rel: &str, writable: &[String]) -> Result<PathBuf, String> {
    if rel.is_empty() {
        return Err("空のパスです".into());
    }
    if rel.starts_with('/') {
        return Err(format!("{rel:?}: 絶対パスは書けません"));
    }
    if rel.contains('\\') || rel.contains('\0') {
        return Err(format!("{rel:?}: 使えない文字が含まれています"));
    }
    let parts: Vec<&str> = rel.split('/').collect();
    for p in &parts {
        match *p {
            ".." => return Err(format!("{rel:?}: `..` は使えません")),
            "" | "." => return Err(format!("{rel:?}: 空の要素や `.` は使えません")),
            ".git" => return Err(format!("{rel:?}: `.git` の中には書けません")),
            _ => {}
        }
    }
    if !is_writable(rel, writable) {
        return Err(format!(
            "{rel:?}: 書いてよい場所(writable: {})の外です",
            if writable.is_empty() {
                "なし".to_string()
            } else {
                writable.join(", ")
            }
        ));
    }
    let mut path = worktree.to_path_buf();
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        let last = i + 1 == parts.len();
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(format!("{rel:?}: 調べられません: {e}")),
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!("{rel:?}: シンボリックリンクを経由します"));
            }
            Ok(m) if !last && !m.is_dir() => {
                return Err(format!("{rel:?}: 途中がディレクトリではありません"));
            }
            Ok(m) if last && !m.is_file() => {
                return Err(format!("{rel:?}: 書き込み先が普通のファイルではありません"));
            }
            Ok(_) => {}
        }
    }
    Ok(worktree.join(rel))
}

/// すべて検査してから書く。1つでも不正なら何も書かない。書いたパスを返す。
pub fn apply(worktree: &Path, out: &FilesOut, writable: &[String]) -> Result<Vec<String>, String> {
    let mut errs = Vec::new();
    let mut seen = BTreeSet::new();
    let mut targets = Vec::new();
    for f in &out.files {
        if !seen.insert(f.path.as_str()) {
            errs.push(format!("{:?}: 同じパスが2回あります", f.path));
            continue;
        }
        match check_path(worktree, &f.path, writable) {
            Ok(p) => targets.push((p, f)),
            Err(e) => errs.push(e),
        }
    }
    if !errs.is_empty() {
        return Err(format!(
            "AI の出力に不正なパスがあるため、何も書きませんでした:\n{}",
            errs.join("\n")
        ));
    }
    let mut written = Vec::new();
    for (p, f) in targets {
        if let Some(dir) = p.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("{} を作れません: {e}", dir.display()))?;
        }
        fs::write(&p, f.content.as_bytes())
            .map_err(|e| format!("{} に書けません: {e}", p.display()))?;
        written.push(f.path.clone());
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique_dir;
    use std::os::unix::fs::symlink;

    fn out(files: &[(&str, &str)]) -> FilesOut {
        FilesOut {
            files: files
                .iter()
                .map(|(p, c)| FileOut {
                    path: p.to_string(),
                    content: c.to_string(),
                })
                .collect(),
        }
    }

    fn w() -> Vec<String> {
        vec!["src/".into(), "tests/".into()]
    }

    #[test]
    fn writes_multiple_files() {
        let d = unique_dir("apply_ok");
        let written = apply(
            &d,
            &out(&[
                ("src/lib.rs", "fn a() {}\r\n"),
                ("src/x/y.rs", ""),
                ("tests/t.rs", "t"),
            ]),
            &w(),
        )
        .unwrap();
        assert_eq!(written, ["src/lib.rs", "src/x/y.rs", "tests/t.rs"]);
        assert_eq!(
            fs::read_to_string(d.join("src/lib.rs")).unwrap(),
            "fn a() {}\r\n"
        );
        assert_eq!(fs::read_to_string(d.join("src/x/y.rs")).unwrap(), "");
        // 既存のファイルは上書きできる
        apply(&d, &out(&[("src/lib.rs", "new")]), &w()).unwrap();
        assert_eq!(fs::read_to_string(d.join("src/lib.rs")).unwrap(), "new");
        // 空の一覧は何もしない
        assert!(apply(&d, &out(&[]), &w()).unwrap().is_empty());
    }

    #[test]
    fn rejects_bad_paths() {
        let d = unique_dir("apply_bad");
        for bad in [
            "",
            "/etc/passwd",
            "/tmp/x",
            "../x",
            "src/../../x",
            "src/../Cargo.toml",
            "src//a.rs",
            "./src/a.rs",
            "src/./a.rs",
            "src/a.rs/",
            "src\\a.rs",
            "src/a\0.rs",
            "Cargo.toml",
            "srcx/a.rs",
            "src",
            "src/.git/config",
            ".git/hooks/pre-commit",
        ] {
            assert!(check_path(&d, bad, &w()).is_err(), "{bad:?}");
        }
        // writable が空なら、すべて拒否
        assert!(check_path(&d, "src/a.rs", &[]).is_err());
    }

    #[test]
    fn rejects_symlinks_anywhere() {
        let d = unique_dir("apply_symlink");
        let wt = d.join("wt");
        let outside = d.join("outside");
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), "keep").unwrap();
        // 途中のディレクトリがリンク
        symlink(&outside, wt.join("src/link")).unwrap();
        // 書き込み先がリンク
        symlink(outside.join("secret"), wt.join("src/file.rs")).unwrap();
        // 壊れたリンク
        symlink(outside.join("nothing"), wt.join("src/dangling.rs")).unwrap();
        // writable 自体がリンク
        symlink(&outside, wt.join("tests")).unwrap();
        for bad in [
            "src/link/secret",
            "src/link/new.rs",
            "src/file.rs",
            "src/dangling.rs",
            "tests/a.rs",
        ] {
            let e = check_path(&wt, bad, &w()).unwrap_err();
            assert!(e.contains("シンボリックリンク"), "{bad}: {e}");
        }
        assert!(apply(&wt, &out(&[("src/link/secret", "pwned")]), &w()).is_err());
        assert_eq!(fs::read_to_string(outside.join("secret")).unwrap(), "keep");
        assert!(!outside.join("nothing").exists());
    }

    #[test]
    fn rejects_dirs_and_files_in_the_way() {
        let d = unique_dir("apply_shape");
        fs::create_dir_all(d.join("src/dir")).unwrap();
        fs::write(d.join("src/file"), "f").unwrap();
        assert!(
            check_path(&d, "src/dir", &w())
                .unwrap_err()
                .contains("普通のファイル")
        );
        assert!(
            check_path(&d, "src/file/x.rs", &w())
                .unwrap_err()
                .contains("ディレクトリではありません")
        );
    }

    #[test]
    fn one_bad_path_means_nothing_is_written() {
        let d = unique_dir("apply_all_or_nothing");
        for bad in ["../evil.rs", "/abs.rs", "Cargo.toml", "src/../x"] {
            let e = apply(
                &d,
                &out(&[("src/a.rs", "a"), (bad, "x"), ("src/b.rs", "b")]),
                &w(),
            )
            .unwrap_err();
            assert!(e.contains("何も書きませんでした"), "{e}");
            assert!(
                !d.join("src").exists(),
                "{bad}: 1つでも不正なら何も書かない"
            );
        }
        // 重複も同じ
        assert!(apply(&d, &out(&[("src/a.rs", "1"), ("src/a.rs", "2")]), &w()).is_err());
        assert!(!d.join("src").exists());
    }

    #[test]
    fn parse_is_strict() {
        assert_eq!(
            parse_files(r#"{"files":[{"path":"src/a.rs","content":"x"}]}"#).unwrap(),
            out(&[("src/a.rs", "x")])
        );
        for bad in [
            "",
            "{",
            "[]",
            r#"{"files":{}}"#,
            r#"{"files":[{"path":"a"}]}"#,
            r#"{"files":[{"path":"a","content":1}]}"#,
            r#"{"files":[{"path":"a","content":"x","mode":"755"}]}"#,
            r#"{"files":[],"note":"done"}"#,
            "```json\n{\"files\":[]}\n```",
        ] {
            assert!(parse_files(bad).is_err(), "{bad}");
        }
    }
}
