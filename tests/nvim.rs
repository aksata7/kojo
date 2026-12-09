//! kojo.nvim(nvim/ 以下の Lua)を headless の Neovim で動かすテスト。
//! 偽のエージェントのリポジトリで、画面から一覧・詳細・承認・却下を行う。

mod common;

use common::repo::{Repo, text};
use std::path::Path;

#[test]
fn kojo_nvim() {
    if !Path::new("/usr/bin/nvim").exists() {
        eprintln!("nvim が無いので飛ばします");
        return;
    }
    let r = Repo::new("nvim_ui", 2, true);
    r.new_task("0001");
    r.new_task("0002");
    assert_eq!(r.kojo(&["run", "0001"]).status.code(), Some(10));
    assert_eq!(r.kojo(&["run", "0002"]).status.code(), Some(10));
    // 0003: 最後まで進めたタスク。段階 b はコードを書き、b と c は claude の形の usage を出す
    r.flag("usage-b");
    r.flag("usage-c");
    r.flag("src-b");
    r.new_task("0003");
    assert_eq!(r.kojo(&["run", "0003"]).status.code(), Some(10));
    assert!(
        r.kojo(&["approve", "0003", "a", "--by", "setup"])
            .status
            .success()
    );
    assert_eq!(r.kojo(&["run", "0003"]).status.code(), Some(0));
    let ran = (r.count("b"), r.count("c"));

    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let out =
        r.sb.command("/usr/bin/nvim", &r.root)
            .args(["--headless", "--clean", "-n", "-i", "NONE", "-l"])
            .arg(manifest.join("tests/nvim/run.lua"))
            .env("KOJO_BIN", env!("CARGO_BIN_EXE_kojo"))
            .env("KOJO_PLUGIN", manifest.join("nvim"))
            .env("KOJO_REPO", &r.root)
            .output()
            .expect("nvim を起動できること");
    let all = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
    assert!(
        out.status.success() && text(&out.stdout).contains("KOJO_NVIM_OK"),
        "{all}"
    );
    // 画面からは AI を起動しない
    assert_eq!((r.count("b"), r.count("c")), ran);
}
