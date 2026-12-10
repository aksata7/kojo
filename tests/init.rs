mod common;

use common::Sandbox;
use std::fs;

#[test]
fn init_creates_kojo_dir() {
    let sb = Sandbox::new("init_creates");
    let repo = sb.git_repo("repo");
    let out = sb.kojo(&repo, &["init"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let k = repo.join(".kojo");
    assert_eq!(fs::read_to_string(k.join(".gitignore")).unwrap(), "*\n");
    assert!(k.join("project.toml").is_file());
    assert!(k.join("protocols").is_dir());
    assert!(k.join("tasks").is_dir());

    // .kojo/ は git から見えない。リポジトリの .gitignore には触らない。
    let st = sb.git(&repo, &["status", "--porcelain", "--untracked-files=all"]);
    assert_eq!(String::from_utf8_lossy(&st.stdout), "");
    assert!(!repo.join(".gitignore").exists());
}

#[test]
fn init_twice_does_not_overwrite() {
    let sb = Sandbox::new("init_twice");
    let repo = sb.git_repo("repo");
    assert!(sb.kojo(&repo, &["init"]).status.success());

    let p = repo.join(".kojo/project.toml");
    fs::write(&p, "[gates]\nbuild = [\"true\"]\n").unwrap();
    let out = sb.kojo(&repo, &["init"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        fs::read_to_string(&p).unwrap(),
        "[gates]\nbuild = [\"true\"]\n"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("既存"));
}

#[test]
fn init_outside_git_fails_and_creates_nothing() {
    let sb = Sandbox::new("init_nogit");
    // 一時ディレクトリは target/ の下 = kojo 自身の git リポジトリの中なので、
    // GIT_CEILING_DIRECTORIES で上への探索を止める。
    let dir = sb.dir.join("plain");
    fs::create_dir_all(&dir).unwrap();
    let out = sb
        .command(env!("CARGO_BIN_EXE_kojo"), &dir)
        .env("GIT_CEILING_DIRECTORIES", &sb.dir)
        .arg("init")
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!dir.join(".kojo").exists());
}

#[test]
fn init_from_subdir_uses_repo_root() {
    let sb = Sandbox::new("init_subdir");
    let repo = sb.git_repo("repo");
    let sub = repo.join("a/b");
    fs::create_dir_all(&sub).unwrap();
    let out = sb.kojo(&sub, &["init"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(repo.join(".kojo/.gitignore").is_file());
    assert!(!sub.join(".kojo").exists());
}

#[test]
fn bad_args_exit_2() {
    let sb = Sandbox::new("bad_args");
    for args in [
        &[][..],
        &["bogus"][..],
        &["init", "x"][..],
        &["new", "t"][..],
        &["reject", "t", "s"][..],
    ] {
        let out = sb.kojo(&sb.dir, args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(!out.stderr.is_empty());
    }
}

#[test]
fn help_and_version() {
    let sb = Sandbox::new("help");
    let out = sb.kojo(&sb.dir, &["--help"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("kojo init"));
    let out = sb.kojo(&sb.dir, &["--version"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("kojo "));
}

#[test]
fn fake_claude_detector_works() {
    // 検出の仕組み自体が働くことを確かめる(偽 claude を直接呼んで印ができるか)。
    let sb = Sandbox::new("detector");
    let out = sb.command("claude", &sb.dir).output().unwrap();
    assert_eq!(out.status.code(), Some(99));
    assert!(sb.marker.exists());
    // 印ができたので、Drop で失敗しないよう印の名前を付け替えて退避する(削除はしない)。
    fs::rename(&sb.marker, sb.dir.join("detector-ok")).unwrap();
}

/// Rust のプロジェクト(Cargo.toml がある)では、ゲートを docker で隔離する設定を書く。
#[test]
fn init_in_rust_project_isolates_gates_in_docker() {
    let sb = Sandbox::new("init_rust");
    let repo = sb.git_repo("repo");
    fs::write(repo.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
    let out = sb.kojo(&repo, &["init"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("docker pull rust:"));

    let p = repo.join(".kojo/project.toml");
    let v: toml::Table = toml::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
    let pre: Vec<&str> = v["gate_prefix"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap())
        .collect();
    assert_eq!(pre[0], "docker");
    let id = |f: &str| {
        let o = std::process::Command::new("id").arg(f).output().unwrap();
        String::from_utf8(o.stdout).unwrap().trim().to_string()
    };
    let user = format!("{}:{}", id("-u"), id("-g"));
    assert!(
        pre.windows(2).any(|w| w == ["--user", user.as_str()]),
        "{pre:?}"
    );
    assert!(
        pre.windows(2).any(|w| w == ["--network", "none"]),
        "{pre:?}"
    );
    assert!(v["gates"].get("test").is_some());

    // 2 回目は上書きしない
    fs::write(&p, "[gates]\nbuild = [\"true\"]\n").unwrap();
    assert!(sb.kojo(&repo, &["init"]).status.success());
    assert_eq!(
        fs::read_to_string(&p).unwrap(),
        "[gates]\nbuild = [\"true\"]\n"
    );
}

/// Cargo.toml が無ければ、今までどおり雛形(隔離なし)。
#[test]
fn init_without_cargo_toml_writes_template() {
    let sb = Sandbox::new("init_plain");
    let repo = sb.git_repo("repo");
    assert!(sb.kojo(&repo, &["init"]).status.success());
    let v: toml::Table =
        toml::from_str(&fs::read_to_string(repo.join(".kojo/project.toml")).unwrap()).unwrap();
    assert!(v.get("gate_prefix").is_none());
}
