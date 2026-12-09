//! M7: ゲートを、ネットワークの無いコンテナの中で動かす(gate_prefix)。
//!
//! docker が使える環境で、人が手で実行する(既定では実行しない):
//!
//!     docker pull alpine:3.20
//!     cargo test --test gate_prefix -- --ignored
//!
//! 別のイメージやコマンドを使うときは KOJO_TEST_IMAGE / KOJO_TEST_DOCKER を指定する
//! (例: KOJO_TEST_DOCKER=podman)。イメージは取りに行かない(--pull=never)。

mod common;

use common::repo::{Repo, text};
use std::fs;

#[test]
#[ignore = "docker(または podman)と alpine イメージが必要。人が手で実行する"]
fn gates_run_in_container_without_network() {
    let docker = std::env::var("KOJO_TEST_DOCKER").unwrap_or_else(|_| "docker".into());
    let image = std::env::var("KOJO_TEST_IMAGE").unwrap_or_else(|_| "alpine:3.20".into());
    let r = Repo::new("gp_docker", 1, false);

    // docker は PATH の外にあることがあるので、絶対パスにする
    let which = std::process::Command::new("sh")
        .args(["-c", &format!("command -v {docker}")])
        .output()
        .unwrap();
    let docker_path = text(&which.stdout).trim().to_string();
    assert!(!docker_path.is_empty(), "{docker} が見つかりません");

    // テストの kojo は HOME を空のディレクトリにして起動するので、docker が ~/.docker の
    // 接続先(コンテキスト)を読めない。本来の環境での接続先を調べて DOCKER_HOST で渡す。
    let docker_host = std::env::var("DOCKER_HOST").ok().or_else(|| {
        let o = std::process::Command::new(&docker_path)
            .args([
                "context",
                "inspect",
                "--format",
                "{{.Endpoints.docker.Host}}",
            ])
            .output()
            .ok()?;
        let h = text(&o.stdout).trim().to_string();
        (o.status.success() && !h.is_empty()).then_some(h)
    });

    // test ゲート: コンテナの中で、/work に worktree が見えること、
    // ネットワークが lo しか無いこと、を確かめる
    let check = "set -e; test \"$(pwd)\" = /work; test -f B.md; \
                 test \"$(ls /sys/class/net)\" = lo; echo in-container-ok";
    fs::write(
        r.root.join(".kojo/project.toml"),
        format!(
            r#"gate_prefix = [{docker_path:?}, "run", "--rm", "--pull=never", "--network", "none",
               "-v", "{{{{worktree}}}}:/work", "-w", "/work", {image:?}]

[gates]
build = ["true"]
test = ["sh", "-c", {check:?}]
"#
        ),
    )
    .unwrap();
    r.new_task("0001");
    // docker はソケットに HOME などが要ることがあるので、kojo の環境を少し広げる
    let out =
        r.sb.command(env!("CARGO_BIN_EXE_kojo"), &r.root)
            .env(
                "PATH",
                format!("{}:/usr/local/bin:/usr/bin:/bin", r.sb.bin.display()),
            )
            .envs(docker_host.iter().map(|h| ("DOCKER_HOST", h.as_str())))
            .args(["run", "0001"])
            .output()
            .unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "stdout:\n{}\nstderr:\n{}",
        text(&out.stdout),
        text(&out.stderr)
    );
    let log = fs::read_to_string(r.task("0001").join("logs/b/attempt-1/gate-test.stdout")).unwrap();
    assert!(log.contains("in-container-ok"), "{log}");

    // ネットワークに出ようとするゲートは落ちる
    let r2 = Repo::new("gp_docker_net", 1, false);
    fs::write(
        r2.root.join(".kojo/project.toml"),
        format!(
            r#"gate_prefix = [{docker_path:?}, "run", "--rm", "--pull=never", "--network", "none",
               "-v", "{{{{worktree}}}}:/work", "-w", "/work", {image:?}]

[gates]
build = ["true"]
test = ["sh", "-c", "wget -q -T 3 -O /dev/null http://example.com"]
"#
        ),
    )
    .unwrap();
    r2.new_task("0001");
    let out = r2
        .sb
        .command(env!("CARGO_BIN_EXE_kojo"), &r2.root)
        .env(
            "PATH",
            format!("{}:/usr/local/bin:/usr/bin:/bin", r2.sb.bin.display()),
        )
        .envs(docker_host.iter().map(|h| ("DOCKER_HOST", h.as_str())))
        .args(["run", "0001"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(11), "{}", text(&out.stdout));
}
