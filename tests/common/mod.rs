//! 統合テストの共通部品(§9.1)。
//!
//! - 一時ディレクトリは `CARGO_TARGET_TMPDIR`(target/ の下)に一意名で作り、消さない。
//! - `bin/claude` に偽の claude を置く。呼ばれたら印のファイルを書いて終了コード 99 で終わる。
//! - kojo は `PATH=<tmp>/bin:/usr/bin:/bin` だけで起動する。
//! - テストの最後(Drop)で印のファイルが無いことを確かめる。あればテスト失敗。

#![allow(dead_code)]

pub mod http;
pub mod repo;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU32 = AtomicU32::new(0);

pub struct Sandbox {
    pub dir: PathBuf,
    pub bin: PathBuf,
    pub home: PathBuf,
    pub marker: PathBuf,
}

impl Sandbox {
    pub fn new(name: &str) -> Sandbox {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join(format!("{name}-{}-{nanos}-{n}", std::process::id()));
        let bin = dir.join("bin");
        let home = dir.join("home");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&home).unwrap();
        let marker = dir.join("CLAUDE_WAS_CALLED");
        let fake = bin.join("claude");
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\necho \"$0 $*\" >> '{}'\nexit 99\n",
                marker.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        Sandbox {
            dir,
            bin,
            home,
            marker,
        }
    }

    pub fn path_env(&self) -> String {
        format!("{}:/usr/bin:/bin", self.bin.display())
    }

    /// 決まった環境で外部コマンドを用意する(kojo でも git でも)。
    pub fn command(&self, program: impl AsRef<std::ffi::OsStr>, cwd: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(cwd)
            .env_clear()
            .env("PATH", self.path_env())
            .env("HOME", &self.home)
            .env("LANG", "C.UTF-8")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "kojo-test")
            .env("GIT_AUTHOR_EMAIL", "kojo-test@example.invalid")
            .env("GIT_COMMITTER_NAME", "kojo-test")
            .env("GIT_COMMITTER_EMAIL", "kojo-test@example.invalid");
        c
    }

    pub fn kojo(&self, cwd: &Path, args: &[&str]) -> Output {
        self.command(env!("CARGO_BIN_EXE_kojo"), cwd)
            .args(args)
            .output()
            .expect("kojo を起動できること")
    }

    pub fn git(&self, cwd: &Path, args: &[&str]) -> Output {
        let out = self
            .command("git", cwd)
            .args(args)
            .output()
            .expect("git を起動できること");
        assert!(
            out.status.success(),
            "git {args:?} が失敗: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out
    }

    /// `dir/<name>` に git リポジトリを作る。
    pub fn git_repo(&self, name: &str) -> PathBuf {
        let repo = self.dir.join(name);
        fs::create_dir_all(&repo).unwrap();
        self.git(&repo, &["init", "-q"]);
        repo
    }

    pub fn assert_no_ai_called(&self) {
        assert!(
            !self.marker.exists(),
            "偽の claude が呼ばれた(本物の AI を呼ぶ経路がある): {}",
            fs::read_to_string(&self.marker).unwrap_or_default()
        );
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.assert_no_ai_called();
        }
    }
}
