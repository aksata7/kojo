//! 統合テスト用: 偽のエージェントと工程 "t"(a → b → c [→ accept])を持つリポジトリ。

use super::Sandbox;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Output;

pub struct Repo {
    pub sb: Sandbox,
    pub root: PathBuf,
}

impl Repo {
    /// コミットが1つあり、kojo init 済みで、偽のエージェントと工程 "t" を持つリポジトリ。
    pub fn new(name: &str, stage_b_max: u32, approval_a: bool) -> Repo {
        Repo::with(name, stage_b_max, approval_a, false)
    }

    /// `accept`: 最後に AI のいない承認だけの段階 "accept" を足す。
    pub fn with(name: &str, stage_b_max: u32, approval_a: bool, accept: bool) -> Repo {
        let sb = Sandbox::new(name);
        let root = sb.git_repo("repo");
        fs::write(root.join("README"), "hi\n").unwrap();
        sb.git(&root, &["add", "README"]);
        sb.git(&root, &["commit", "-q", "-m", "init"]);
        let out = sb.kojo(&root, &["init"]);
        assert!(out.status.success());
        fs::write(
            root.join(".kojo/project.toml"),
            "[gates]\nbuild = [\"true\"]\ntest = [\"/bin/sh\", \"-c\", \"test -f B.md\"]\n",
        )
        .unwrap();

        let d = sb.dir.display().to_string();
        let agent = sb.dir.join("agent.sh");
        fs::write(
            &agent,
            format!(
                r#"#!/bin/sh
cat > /dev/null
echo "$KOJO_ATTEMPT" >> "{d}/count-$KOJO_STAGE"
if [ -f "{d}/fail-$KOJO_STAGE" ]; then exit 1; fi
if [ -f "{d}/evil-$KOJO_STAGE" ]; then echo x > evil.txt; fi
if [ -f "{d}/fakegit-$KOJO_STAGE" ]; then
  # .git を偽のリポジトリに向ける(Write だけでできる)。git が読めば fsmonitor が印を書く
  mkdir -p fake/objects fake/refs/heads
  echo 'ref: refs/heads/main' > fake/HEAD
  printf '[core]\n\trepositoryformatversion = 0\n\tfsmonitor = "touch {d}/FSMONITOR_RAN; false"\n' > fake/config
  echo 'gitdir: fake' > .git
fi
if [ -f "{d}/src-$KOJO_STAGE" ]; then mkdir -p src; echo "// $KOJO_STAGE" > "src/$KOJO_STAGE.rs"; fi
if [ -f "{d}/usage-$KOJO_STAGE" ]; then echo '{{"type":"result","result":"完了しました","total_cost_usd":0.5,"usage":{{"input_tokens":123,"output_tokens":45}}}}'; fi
case "$KOJO_STAGE" in
  a) echo spec > A.md ;;
  b)
    if [ -f "{d}/crash-b" ] && [ ! -f "{d}/allow-b" ]; then kill -KILL $PPID; sleep 2; exit 1; fi
    echo impl > B.md ;;
  c) echo '{{"verdict":"PASS","findings":[]}}' > R.json ;;
esac
"#
            ),
        )
        .unwrap();
        fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();

        let approval = if approval_a { "approval = true" } else { "" };
        let accept = if accept {
            "[[stage]]\nid = \"accept\"\napproval = true\n"
        } else {
            ""
        };
        let proto = format!(
            r#"
name = "t"
version = "0.1"

[[stage]]
id = "a"
agent = "fake"
prompt = "prompts/a.md"
outputs = ["A.md"]
max_attempts = 1
timeout_sec = 10
{approval}

[[stage]]
id = "b"
agent = "fake"
prompt = "prompts/b.md"
inputs = ["A.md"]
outputs = ["B.md"]
gates = ["build", "test"]
max_attempts = {stage_b_max}
timeout_sec = 10

[[stage]]
id = "c"
agent = "fake"
prompt = "prompts/b.md"
inputs = ["B.md"]
outputs = ["R.json"]
verdict_file = "R.json"
max_attempts = 1
timeout_sec = 10

{accept}

[agents.fake]
kind = "command"
cmd = [{:?}]
"#,
            agent.display().to_string()
        );
        let pdir = root.join(".kojo/protocols");
        fs::create_dir_all(pdir.join("prompts")).unwrap();
        fs::write(pdir.join("t.toml"), proto).unwrap();
        fs::write(pdir.join("prompts/a.md"), "goal: {{goal}}\n").unwrap();
        fs::write(pdir.join("prompts/b.md"), "{{inputs}}\n{{feedback}}").unwrap();
        Repo { sb, root }
    }

    pub fn kojo(&self, args: &[&str]) -> Output {
        self.sb.kojo(&self.root, args)
    }

    pub fn new_task(&self, id: &str) {
        let out = self.kojo(&["new", id, "--protocol", "t", "--goal", "足し算"]);
        assert!(out.status.success(), "{}", text(&out.stderr));
    }

    pub fn count(&self, stage: &str) -> usize {
        fs::read_to_string(self.sb.dir.join(format!("count-{stage}")))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    pub fn task(&self, id: &str) -> PathBuf {
        self.root.join(".kojo/tasks").join(id)
    }

    pub fn state(&self, id: &str) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(self.task(id).join("state.json")).unwrap())
            .unwrap()
    }

    pub fn stage_state(&self, id: &str, idx: usize) -> serde_json::Value {
        self.state(id)["stages"][idx]["state"].clone()
    }

    pub fn flag(&self, name: &str) {
        fs::write(self.sb.dir.join(name), "").unwrap();
    }
}

pub fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}
