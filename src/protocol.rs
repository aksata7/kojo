//! 工程定義(TOML)の読み込み・探索・検証(§5.1)。
//!
//! 探す順番(先に見つかったものを使う。見つかったファイルが不正なら、次へは進まずエラー):
//! 1. `<repo>/.kojo/protocols/<名前>.toml`
//! 2. `~/.config/kojo/protocols/<名前>.toml`
//! 3. 組み込みの標準工程

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::project::{Project, check_argv};

/// 組み込みの標準工程。
pub const BUILTIN_BASIC: &str = include_str!("../protocols/basic.toml");
/// 組み込みの標準工程(既定): basic と同じ段階で、claude を sbx の中で動かす。
pub const BUILTIN_SBX: &str = include_str!("../protocols/sbx.toml");

/// `kojo new` で `--protocol` を省いたときの工程。
pub const DEFAULT_PROTOCOL: &str = "sbx";

const BUILTINS: &[(&str, &str)] = &[("basic", BUILTIN_BASIC), ("sbx", BUILTIN_SBX)];

/// 組み込みの工程が参照する指示の雛形(パスは protocols/ からの相対)。
const BUILTIN_PROMPTS: &[(&str, &str)] = &[
    (
        "prompts/spec.md",
        include_str!("../protocols/prompts/spec.md"),
    ),
    (
        "prompts/implement.md",
        include_str!("../protocols/prompts/implement.md"),
    ),
    (
        "prompts/review.md",
        include_str!("../protocols/prompts/review.md"),
    ),
];

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Protocol {
    pub name: String,
    pub version: String,
    #[serde(rename = "stage", default)]
    pub stages: Vec<Stage>,
    #[serde(default)]
    pub agents: BTreeMap<String, Agent>,
    /// タスクを作ったとき(`kojo new` と `kojo bench`)に1回実行するコマンド(任意)。
    /// 例: worktree を入れたサンドボックスを作る `sbx create --name {{sandbox}} ... {{worktree}}`。
    #[serde(default)]
    pub setup_cmd: Option<Vec<String>>,
    /// `kojo bench` の各回の終わりに実行するコマンド(任意)。例: `sbx stop {{sandbox}}`。
    #[serde(default)]
    pub teardown_cmd: Option<Vec<String>>,
    /// タスクが終わったあとの片付けのコマンド(任意)。kojo は実行せず、`kojo status` に表示するだけ。
    /// 例: サンドボックスを消す `sbx rm {{sandbox}}`。
    #[serde(default)]
    pub cleanup_cmds: Vec<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub id: String,
    pub description: Option<String>,
    /// 使うエージェント。無ければ AI を起動しない段階(人の承認だけ、など)。
    pub agent: Option<String>,
    /// AI に渡す指示の雛形。`agent` があるときは必須。
    pub prompt: Option<String>,
    #[serde(default)]
    pub inputs: Vec<String>,
    #[serde(default)]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub gates: Vec<String>,
    #[serde(default)]
    pub approval: bool,
    pub verdict_file: Option<String>,
    /// local-llm の AI に見せる worktree のファイル(`/` で終わればディレクトリ)。
    /// local-llm は自分でファイルを読めないため。.gitignore されたものは入れない。
    #[serde(default)]
    pub context: Vec<String>,
    /// `agent` があるときは必須。正の数。
    pub max_attempts: Option<u32>,
    /// `agent` があるときは必須。正の数。
    pub timeout_sec: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Agent {
    Command {
        cmd: Vec<String>,
        /// 時間切れでプロセスグループを止めたあとに実行するコマンド(任意)。
        /// 例: サンドボックスの中に残ったプロセスを止める `sbx stop {{sandbox}}`。
        #[serde(default)]
        stop_cmd: Option<Vec<String>>,
    },
    LocalLlm {
        endpoint: String,
        /// リクエストに入れるモデル名(任意)。Docker Model Runner などモデルを選ぶ API で使う。
        #[serde(default)]
        model: Option<String>,
    },
}

/// どこから読み込んだか。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Repo(PathBuf),
    User(PathBuf),
    Builtin,
}

#[derive(Debug, Clone)]
pub struct Loaded {
    pub protocol: Protocol,
    pub source: Source,
    /// 読み込んだ TOML の原文(タスク作成時にそのままコピーする)。
    pub text: String,
}

impl Loaded {
    /// 段階の `prompt` を読む。ファイルから読んだ工程では、そのファイルのあるディレクトリからの相対。
    /// 組み込みの工程では、組み込みの雛形から探す。
    pub fn prompt(&self, rel: &str) -> Result<String, String> {
        check_rel_path(rel).map_err(|e| format!("prompt {rel:?}: {e}"))?;
        match &self.source {
            Source::Builtin => BUILTIN_PROMPTS
                .iter()
                .find(|(p, _)| *p == rel)
                .map(|(_, t)| t.to_string())
                .ok_or_else(|| format!("組み込みの雛形 {rel:?} がありません")),
            Source::Repo(file) | Source::User(file) => {
                let base = file.parent().unwrap_or(Path::new("."));
                let path = base.join(rel);
                fs::read_to_string(&path)
                    .map_err(|e| format!("雛形 {} を読めません: {e}", path.display()))
            }
        }
    }
}

/// コマンドの置き換えは {{task}}・{{worktree}}・{{sandbox}} だけ。
fn check_cmd_placeholders<'a>(
    what: &str,
    args: impl Iterator<Item = &'a String>,
    errs: &mut Vec<String>,
) {
    for a in args {
        let rest = a
            .replace("{{task}}", "")
            .replace("{{worktree}}", "")
            .replace("{{sandbox}}", "");
        if rest.contains("{{") || rest.contains("}}") {
            errs.push(format!(
                "{what} の {a:?} に未知の置き換えがあります(使えるのは {{{{task}}}}・{{{{worktree}}}}・{{{{sandbox}}}} だけ)"
            ));
        }
    }
}

impl Protocol {
    /// TOML の文字列から読み込み、それだけで分かる範囲を検証する。
    /// ゲート名の存在は [`Protocol::check_gates`] で確かめる。
    pub fn parse(text: &str) -> Result<Protocol, String> {
        let p: Protocol = toml::from_str(text).map_err(|e| format!("工程定義を読めません: {e}"))?;
        p.validate()?;
        Ok(p)
    }

    pub fn validate(&self) -> Result<(), String> {
        let mut errs = Vec::new();
        if let Err(e) = check_ident(&self.name) {
            errs.push(format!("name {:?}: {e}", self.name));
        }
        if self.version.trim().is_empty() {
            errs.push("version が空です".into());
        }
        if self.stages.is_empty() {
            errs.push("stage が1つもありません".into());
        }

        for (what, c) in [
            ("setup_cmd", &self.setup_cmd),
            ("teardown_cmd", &self.teardown_cmd),
        ] {
            if let Some(c) = c {
                check_argv(what, c, &mut errs);
                check_cmd_placeholders(what, c.iter(), &mut errs);
            }
        }

        for (i, c) in self.cleanup_cmds.iter().enumerate() {
            let what = format!("cleanup_cmds[{i}]");
            check_argv(&what, c, &mut errs);
            check_cmd_placeholders(&what, c.iter(), &mut errs);
        }

        for (name, agent) in &self.agents {
            if let Err(e) = check_ident(name) {
                errs.push(format!("エージェント名 {name:?}: {e}"));
            }
            match agent {
                Agent::Command { cmd, stop_cmd } => {
                    check_argv(&format!("エージェント {name:?}"), cmd, &mut errs);
                    if let Some(sc) = stop_cmd {
                        check_argv(&format!("エージェント {name:?} の stop_cmd"), sc, &mut errs);
                    }
                    check_cmd_placeholders(
                        &format!("エージェント {name:?}: cmd"),
                        cmd.iter().chain(stop_cmd.iter().flatten()),
                        &mut errs,
                    );
                }
                Agent::LocalLlm { endpoint, model } => {
                    if !(endpoint.starts_with("http://") || endpoint.starts_with("https://")) {
                        errs.push(format!(
                            "エージェント {name:?}: endpoint は http:// か https:// で始めてください"
                        ));
                    }
                    if let Some(m) = model
                        && (m.trim().is_empty() || m.trim() != m)
                    {
                        errs.push(format!(
                            "エージェント {name:?}: model {m:?} が空か、前後に空白があります"
                        ));
                    }
                }
            }
        }

        let mut seen_ids = BTreeSet::new();
        // それより前の段階の outputs をすべて集めたもの
        let mut earlier_outputs: BTreeSet<&str> = BTreeSet::new();
        for (i, s) in self.stages.iter().enumerate() {
            let at = format!("stage[{i}] {:?}", s.id);
            if let Err(e) = check_ident(&s.id) {
                errs.push(format!("{at}: id {e}"));
            }
            if !seen_ids.insert(s.id.as_str()) {
                errs.push(format!("{at}: id が重複しています"));
            }

            for c in &s.context {
                if let Err(e) = check_rel_path(c) {
                    errs.push(format!("{at}: context {c:?}: {e}"));
                }
            }
            if !s.context.is_empty() {
                let local = s
                    .agent
                    .as_ref()
                    .and_then(|a| self.agents.get(a))
                    .is_some_and(|a| matches!(a, Agent::LocalLlm { .. }));
                if !local {
                    errs.push(format!(
                        "{at}: context を使えるのは local-llm のエージェントの段階だけです(command の AI は自分でファイルを読めます)"
                    ));
                }
            }
            match &s.agent {
                Some(a) => {
                    if !self.agents.contains_key(a) {
                        errs.push(format!("{at}: エージェント {a:?} が [agents] にありません"));
                    }
                    if s.prompt.is_none() {
                        errs.push(format!("{at}: agent があるのに prompt がありません"));
                    }
                    if s.max_attempts.is_none() {
                        errs.push(format!("{at}: agent があるのに max_attempts がありません"));
                    }
                    if s.timeout_sec.is_none() {
                        errs.push(format!("{at}: agent があるのに timeout_sec がありません"));
                    }
                }
                None => {
                    if s.prompt.is_some() {
                        errs.push(format!("{at}: agent が無いのに prompt があります"));
                    }
                }
            }
            if s.max_attempts == Some(0) {
                errs.push(format!("{at}: max_attempts は正の数にしてください"));
            }
            if s.timeout_sec == Some(0) {
                errs.push(format!("{at}: timeout_sec は正の数にしてください"));
            }
            if let Some(p) = &s.prompt
                && let Err(e) = check_rel_path(p)
            {
                errs.push(format!("{at}: prompt {p:?}: {e}"));
            }

            check_list(&at, "inputs", &s.inputs, &mut errs);
            check_list(&at, "outputs", &s.outputs, &mut errs);
            for g in &s.gates {
                if let Err(e) = check_ident(g) {
                    errs.push(format!("{at}: ゲート名 {g:?}: {e}"));
                }
            }
            if has_dup(&s.gates) {
                errs.push(format!("{at}: gates に重複があります"));
            }

            for inp in &s.inputs {
                if !earlier_outputs.contains(inp.as_str()) {
                    errs.push(format!(
                        "{at}: inputs の {inp:?} は、前の段階の outputs に含まれていません"
                    ));
                }
            }
            if let Some(v) = &s.verdict_file
                && !s.outputs.contains(v)
            {
                errs.push(format!(
                    "{at}: verdict_file {v:?} が同じ段階の outputs に含まれていません"
                ));
            }
            earlier_outputs.extend(s.outputs.iter().map(String::as_str));
        }

        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("\n"))
        }
    }

    /// 段階が参照するゲートが、すべて project.toml の [gates] にあるか。
    pub fn check_gates(&self, project: &Project) -> Result<(), String> {
        let errs: Vec<String> = self
            .stages
            .iter()
            .flat_map(|s| {
                s.gates
                    .iter()
                    .filter(|g| !project.gates.contains_key(*g))
                    .map(move |g| {
                        format!(
                            "stage {:?}: ゲート {g:?} が project.toml の [gates] にありません",
                            s.id
                        )
                    })
            })
            .collect();
        if errs.is_empty() {
            Ok(())
        } else {
            Err(errs.join("\n"))
        }
    }
}

/// 名前で工程を探して読み込み、検証する。`home` は通常 `$HOME`。
pub fn find(name: &str, repo_root: &Path, home: Option<&Path>) -> Result<Loaded, String> {
    check_ident(name).map_err(|e| format!("工程名 {name:?}: {e}"))?;
    let file = format!("{name}.toml");

    let mut candidates = vec![Source::Repo(repo_root.join(".kojo/protocols").join(&file))];
    if let Some(h) = home {
        candidates.push(Source::User(h.join(".config/kojo/protocols").join(&file)));
    }
    for source in candidates {
        let path = match &source {
            Source::Repo(p) | Source::User(p) => p.clone(),
            Source::Builtin => unreachable!(),
        };
        match fs::metadata(&path) {
            Ok(_) => {
                let text = fs::read_to_string(&path)
                    .map_err(|e| format!("{} を読めません: {e}", path.display()))?;
                let protocol =
                    parse_named(name, &text).map_err(|e| format!("{}:\n{e}", path.display()))?;
                return Ok(Loaded {
                    protocol,
                    source,
                    text,
                });
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{} を調べられません: {e}", path.display())),
        }
    }

    if let Some((_, text)) = BUILTINS.iter().find(|(n, _)| *n == name) {
        let protocol =
            parse_named(name, text).map_err(|e| format!("組み込みの工程 {name}:\n{e}"))?;
        return Ok(Loaded {
            protocol,
            source: Source::Builtin,
            text: text.to_string(),
        });
    }
    Err(format!("工程 {name:?} が見つかりません"))
}

/// 読み込んで、ファイルの中の name が探した名前と一致するか確かめる。
fn parse_named(name: &str, text: &str) -> Result<Protocol, String> {
    let p = Protocol::parse(text)?;
    if p.name != name {
        return Err(format!(
            "ファイルの name {:?} が、指定した名前 {name:?} と一致しません",
            p.name
        ));
    }
    Ok(p)
}

/// ディレクトリ名・ファイル名に使う識別子(段階 id、ゲート名、工程名など)。
/// 英数字と `_` `-` `.` だけ、先頭は英数字、64 文字まで。
pub fn check_ident(s: &str) -> Result<(), String> {
    if s.is_empty() {
        return Err("空です".into());
    }
    if s.len() > 64 {
        return Err("長すぎます(64 文字まで)".into());
    }
    if !s.starts_with(|c: char| c.is_ascii_alphanumeric()) {
        return Err("先頭は英数字にしてください".into());
    }
    if !s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err("使える文字は英数字と _ - . だけです".into());
    }
    Ok(())
}

/// worktree からの相対パス。空・絶対パス・`..` を含むもの・前後の空白は不可。
pub fn check_rel_path(s: &str) -> Result<(), String> {
    if s.trim().is_empty() {
        return Err("空のパスです".into());
    }
    if s.trim() != s {
        return Err("前後に空白があります".into());
    }
    if s.starts_with('/') {
        return Err("絶対パスは使えません".into());
    }
    if s.contains('\\') || s.contains('\0') {
        return Err("使えない文字が含まれています".into());
    }
    if s.split('/').any(|c| c == "..") {
        return Err("`..` は使えません".into());
    }
    Ok(())
}

fn check_list(at: &str, what: &str, items: &[String], errs: &mut Vec<String>) {
    for x in items {
        if let Err(e) = check_rel_path(x) {
            errs.push(format!("{at}: {what} {x:?}: {e}"));
        }
    }
    if has_dup(items) {
        errs.push(format!("{at}: {what} に重複があります"));
    }
}

fn has_dup(items: &[String]) -> bool {
    let mut seen = BTreeSet::new();
    !items.iter().all(|x| seen.insert(x))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique_dir;

    /// 偽のエージェントだけを使う、テスト用の工程。
    const FAKE: &str = r#"
name = "fake"
version = "1"

[[stage]]
id = "a"
agent = "fake"
prompt = "p/a.md"
outputs = ["A.md", "B.md"]
gates = ["build", "test"]
max_attempts = 2
timeout_sec = 10

[[stage]]
id = "b"
agent = "fake"
prompt = "p/b.md"
inputs = ["A.md", "B.md"]
outputs = ["R.json"]
verdict_file = "R.json"
max_attempts = 1
timeout_sec = 5

[[stage]]
id = "c"
approval = true

[agents.fake]
kind = "command"
cmd = ["/bin/true"]
"#;

    fn project(gates: &[&str]) -> Project {
        Project {
            gates: gates
                .iter()
                .map(|g| (g.to_string(), vec!["true".to_string()]))
                .collect(),
            writable: vec![],
            gate_prefix: vec![],
        }
    }

    fn err(text: &str) -> String {
        Protocol::parse(text).expect_err(text)
    }

    #[test]
    fn builtin_sbx_is_basic_in_a_sandbox() {
        let p = Protocol::parse(BUILTIN_SBX).unwrap();
        let basic = Protocol::parse(BUILTIN_BASIC).unwrap();
        assert_eq!(p.name, "sbx");
        assert_eq!(DEFAULT_PROTOCOL, "sbx");
        assert_eq!(p.stages, basic.stages, "段階は basic と同じ");
        // タスクごとにサンドボックスを作り、片付けを案内する
        let setup = p.setup_cmd.as_deref().unwrap();
        assert_eq!(setup[..3], ["sbx", "--no-input", "create"]);
        assert!(setup.windows(2).any(|w| w == ["--name", "{{sandbox}}"]));
        assert_eq!(setup.last().unwrap(), "{{worktree}}");
        assert_eq!(
            p.cleanup_cmds.last().unwrap(),
            &["sbx", "rm", "{{sandbox}}"]
        );
        // claude の引数は basic と同じ(前に sbx exec を付けただけ)
        for (name, a) in &p.agents {
            let (Agent::Command { cmd, .. }, Some(Agent::Command { cmd: orig, .. })) =
                (a, basic.agents.get(name))
            else {
                continue;
            };
            assert_eq!(cmd[7..], orig[..], "{name}");
        }
        // 全エージェントが sbx exec を前置きし、中で claude を起動する
        for (name, a) in &p.agents {
            let Agent::Command { cmd, .. } = a else {
                panic!("{name}")
            };
            assert_eq!(
                cmd[..7],
                [
                    "sbx",
                    "--no-input",
                    "exec",
                    "-i",
                    "-w",
                    "{{worktree}}",
                    "{{sandbox}}"
                ]
            );
            assert_eq!(cmd[7], "claude", "{name}");
            let Agent::Command { stop_cmd, .. } = a else {
                unreachable!()
            };
            assert_eq!(
                stop_cmd.as_deref(),
                Some(&["sbx", "--no-input", "stop", "{{sandbox}}"].map(String::from)[..]),
                "{name}"
            );
        }
        // 段階は basic と同じ
        let b = Protocol::parse(BUILTIN_BASIC).unwrap();
        let ids = |p: &Protocol| p.stages.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&p), ids(&b));
    }

    #[test]
    fn m9_bench_examples_are_valid() {
        let c = Protocol::parse(include_str!("../docs/m9/bench-claude.toml")).unwrap();
        let h = Protocol::parse(include_str!("../docs/m9/bench-hybrid.toml")).unwrap();
        assert_eq!(
            (c.name.as_str(), h.name.as_str()),
            ("bench-claude", "bench-hybrid")
        );
        let ids = |p: &Protocol| p.stages.iter().map(|s| s.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&c), ["spec", "implement", "review"]);
        assert_eq!(ids(&c), ids(&h));
        // ベンチは承認の無い工程だけ
        assert!(c.stages.iter().chain(&h.stages).all(|s| !s.approval));
        // 違うのは implement のエージェントと context だけ
        for (a, b) in c.stages.iter().zip(&h.stages) {
            if a.id == "implement" {
                assert_eq!(a.agent.as_deref(), Some("claude-edit"));
                assert_eq!(b.agent.as_deref(), Some("local"));
                assert!(matches!(h.agents["local"], Agent::LocalLlm { .. }));
                assert_eq!(b.context, ["src/", "Cargo.toml"]);
            } else {
                assert_eq!(a, b);
            }
        }
    }

    #[test]
    fn context_and_model_validation() {
        let local = |stage: &str, agent: &str| {
            format!(
                "name = \"p\"\nversion = \"1\"\n[[stage]]\nid = \"s\"\nagent = \"l\"\nprompt = \"p.md\"\nmax_attempts = 1\ntimeout_sec = 1\n{stage}\n[agents.l]\nkind = \"local-llm\"\nendpoint = \"http://x\"\n{agent}\n"
            )
        };
        assert!(
            Protocol::parse(&local(
                "context = [\"src/\", \"Cargo.toml\"]",
                "model = \"ai/m\""
            ))
            .is_ok()
        );
        assert!(err(&local("context = [\"../x\"]", "")).contains("context"));
        assert!(err(&local("context = [\"/etc\"]", "")).contains("context"));
        assert!(err(&local("", "model = \"\"")).contains("model"));
        assert!(err(&local("", "model = \" m\"")).contains("model"));
        // command の段階には書けない
        let cmd = FAKE.replacen("[[stage]]\n", "[[stage]]\ncontext = [\"src/\"]\n", 1);
        assert_ne!(cmd, FAKE);
        assert!(err(&cmd).contains("local-llm"));
    }

    #[test]
    fn agent_stop_cmd() {
        let with = |v: &str| {
            FAKE.replace(
                r#"cmd = ["/bin/true"]"#,
                &format!("cmd = [\"/bin/true\"]\nstop_cmd = {v}"),
            )
        };
        let p = Protocol::parse(&with(r#"["sbx", "stop", "{{sandbox}}"]"#)).unwrap();
        let Agent::Command { stop_cmd, .. } = p.agents.values().next().unwrap() else {
            panic!()
        };
        assert_eq!(stop_cmd.as_deref().unwrap(), ["sbx", "stop", "{{sandbox}}"]);
        // 書かなければ無し
        let p = Protocol::parse(FAKE).unwrap();
        assert!(matches!(
            p.agents.values().next().unwrap(),
            Agent::Command { stop_cmd: None, .. }
        ));
        assert!(err(&with("[]")).contains("stop_cmd"));
        assert!(err(&with(r#"["sbx", "{{goal}}"]"#)).contains("未知の置き換え"));
        assert!(Protocol::parse(&with(r#""sbx stop""#)).is_err());
        // local-llm には書けない
        let local = FAKE.replace(
            "kind = \"command\"\ncmd = [\"/bin/true\"]",
            "kind = \"local-llm\"\nendpoint = \"http://x\"\nstop_cmd = [\"x\"]",
        );
        assert_ne!(local, FAKE);
        assert!(Protocol::parse(&local).is_err());
    }

    /// sbx 版は、段階が元と同じで、claude はすべてサンドボックスの中で動き、
    /// タスクごとにサンドボックスを作って(setup_cmd)、止める(teardown_cmd、stop_cmd)。
    #[test]
    fn m9_sbx_bench_examples_are_valid() {
        let pairs = [
            (
                include_str!("../docs/m9/bench-claude.toml"),
                include_str!("../docs/m9/bench-sbx-claude.toml"),
                "bench-sbx-claude",
            ),
            (
                include_str!("../docs/m9/bench-hybrid.toml"),
                include_str!("../docs/m9/bench-sbx-hybrid.toml"),
                "bench-sbx-hybrid",
            ),
        ];
        let sandbox = "{{sandbox}}";
        for (plain, sbx, name) in pairs {
            let a = Protocol::parse(plain).unwrap();
            let b = Protocol::parse(sbx).unwrap();
            assert_eq!(b.name, name);
            assert_eq!(a.stages, b.stages, "{name}: 段階は元と同じ");
            let setup = b.setup_cmd.as_deref().unwrap();
            assert_eq!(setup[..3], ["sbx", "--no-input", "create"]);
            assert!(
                setup.windows(2).any(|w| w == ["--name", sandbox]),
                "{setup:?}"
            );
            assert_eq!(setup.last().unwrap(), "{{worktree}}");
            assert_eq!(
                b.teardown_cmd.as_deref().unwrap(),
                ["sbx", "--no-input", "stop", sandbox]
            );
            for (agent, def) in &b.agents {
                match def {
                    Agent::Command { cmd, stop_cmd } => {
                        assert_eq!(
                            cmd[..8],
                            [
                                "sbx",
                                "--no-input",
                                "exec",
                                "-i",
                                "-w",
                                "{{worktree}}",
                                sandbox,
                                "claude"
                            ],
                            "{name} {agent}"
                        );
                        let Agent::Command { cmd: orig, .. } = &a.agents[agent] else {
                            panic!()
                        };
                        assert_eq!(
                            cmd[7..],
                            orig[..],
                            "{name} {agent}: claude の引数は元と同じ"
                        );
                        assert_eq!(
                            stop_cmd.as_deref().unwrap(),
                            ["sbx", "--no-input", "stop", sandbox]
                        );
                    }
                    Agent::LocalLlm { .. } => assert_eq!(def, &a.agents[agent]),
                }
            }
        }
    }

    /// kojo は工程をファイル名で探す(`--protocol X` → `X.toml`)。例の中の name がファイル名と違うと見つからない。
    #[test]
    fn example_names_match_file_names() {
        for (file, text) in [
            ("basic", include_str!("../protocols/basic.toml")),
            ("sbx", include_str!("../protocols/sbx.toml")),
            ("bench-claude", include_str!("../docs/m9/bench-claude.toml")),
            ("bench-hybrid", include_str!("../docs/m9/bench-hybrid.toml")),
            (
                "bench-sbx-claude",
                include_str!("../docs/m9/bench-sbx-claude.toml"),
            ),
            (
                "bench-sbx-hybrid",
                include_str!("../docs/m9/bench-sbx-hybrid.toml"),
            ),
        ] {
            assert_eq!(Protocol::parse(text).unwrap().name, file, "{file}.toml");
        }
    }

    #[test]
    fn setup_and_teardown_cmd() {
        let with = |v: &str| {
            format!(
                "setup_cmd = {v}\nteardown_cmd = [\"sbx\", \"stop\", \"kojo-{{{{task}}}}\"]\n{FAKE}"
            )
        };
        let p = Protocol::parse(&with(
            r#"["sbx", "create", "kojo-{{task}}", "{{worktree}}"]"#,
        ))
        .unwrap();
        assert_eq!(
            p.setup_cmd.as_deref().unwrap(),
            ["sbx", "create", "kojo-{{task}}", "{{worktree}}"]
        );
        assert_eq!(
            p.teardown_cmd.as_deref().unwrap(),
            ["sbx", "stop", "kojo-{{task}}"]
        );
        // 書かなければ無し
        let p = Protocol::parse(FAKE).unwrap();
        assert_eq!((p.setup_cmd, p.teardown_cmd), (None, None));
        assert!(err(&with("[]")).contains("setup_cmd"));
        let e = err(&with(r#"["sbx", "{{goal}}"]"#));
        assert!(
            e.contains("setup_cmd") && e.contains("未知の置き換え"),
            "{e}"
        );
        let e = err(&format!("teardown_cmd = [\" sbx\"]\n{FAKE}"));
        assert!(e.contains("teardown_cmd"), "{e}");
    }

    #[test]
    fn agent_cmd_placeholders() {
        let ok = FAKE.replace(
            r#"cmd = ["/bin/true"]"#,
            r#"cmd = ["sbx", "exec", "-w", "{{worktree}}", "kojo-{{task}}", "claude"]"#,
        );
        assert!(Protocol::parse(&ok).is_ok());
        for bad in ["{{goal}}", "kojo-{{task}", "x}}", "{{ worktree }}"] {
            let t = FAKE.replace(
                r#"cmd = ["/bin/true"]"#,
                &format!("cmd = [\"sbx\", {bad:?}]"),
            );
            assert!(err(&t).contains("未知の置き換え"), "{bad}");
        }
    }

    #[test]
    fn builtin_basic_is_valid() {
        let p = Protocol::parse(BUILTIN_BASIC).unwrap();
        assert_eq!(p.name, "basic");
        let ids: Vec<&str> = p.stages.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["spec", "implement", "review", "accept"]);
        p.check_gates(&project(&["build", "test"])).unwrap();
        assert_eq!(
            p.agents["local"],
            Agent::LocalLlm {
                endpoint: "http://127.0.0.1:8080/v1/chat/completions".into(),
                model: None,
            }
        );
        for name in ["claude-readonly", "claude-edit", "reviewer"] {
            let Agent::Command { cmd, .. } = &p.agents[name] else {
                panic!("{name}")
            };
            // この版の claude に無いオプションを使わない
            assert!(!cmd.iter().any(|x| x == "--max-turns"), "{name}");
            // 暴走の上限(1 ドル)と設定の無効化が入っていること
            let i = cmd
                .iter()
                .position(|x| x == "--max-budget-usd")
                .expect(name);
            assert_eq!(cmd[i + 1], "1", "{name}");
            assert!(cmd.iter().any(|x| x == "--restricted"), "{name}");
        }
    }

    #[test]
    fn multiple_stages_outputs_gates() {
        let p = Protocol::parse(FAKE).unwrap();
        assert_eq!(p.stages.len(), 3);
        assert_eq!(p.stages[0].outputs, ["A.md", "B.md"]);
        assert_eq!(p.stages[0].gates, ["build", "test"]);
        assert_eq!(p.stages[1].inputs, ["A.md", "B.md"]);
        assert!(p.stages[2].approval && p.stages[2].agent.is_none());
        p.check_gates(&project(&["build", "test", "lint"])).unwrap();
    }

    #[test]
    fn missing_gate_in_project() {
        let p = Protocol::parse(FAKE).unwrap();
        // 2つ目のゲートだけが無い場合も見逃さない
        let e = p.check_gates(&project(&["build"])).unwrap_err();
        assert!(e.contains("\"test\"") && !e.contains("\"build\""), "{e}");
        let e = p.check_gates(&project(&[])).unwrap_err();
        assert!(e.contains("\"test\"") && e.contains("\"build\""), "{e}");
    }

    #[test]
    fn crlf_whitespace_no_trailing_newline() {
        let crlf = FAKE.replace('\n', "\r\n");
        assert_eq!(
            Protocol::parse(&crlf).unwrap(),
            Protocol::parse(FAKE).unwrap()
        );
        let padded = format!("  \n\t{}", FAKE.trim_end());
        assert_eq!(
            Protocol::parse(&padded).unwrap(),
            Protocol::parse(FAKE).unwrap()
        );
    }

    #[test]
    fn values_with_spaces_are_not_trimmed_silently() {
        // 前後に空白のある値は、黙って直さずにエラーにする
        assert!(
            err(&FAKE.replace("\"A.md\", \"B.md\"]\ngates", "\"A.md \", \"B.md\"]\ngates"))
                .contains("空白")
        );
        assert!(err(&FAKE.replace("id = \"c\"", "id = \" c\"")).contains("先頭"));
    }

    #[test]
    fn duplicate_stage_id() {
        assert!(err(&FAKE.replace("id = \"c\"", "id = \"a\"")).contains("重複"));
        // 3つ目が1つ目と重複(隣どうしでない)
    }

    #[test]
    fn unknown_agent_or_kind() {
        assert!(
            err(&FAKE.replace(
                "agent = \"fake\"\nprompt = \"p/b.md\"",
                "agent = \"nope\"\nprompt = \"p/b.md\""
            ))
            .contains("\"nope\"")
        );
        assert!(
            err(&FAKE.replace("kind = \"command\"", "kind = \"shell\"")).contains("読めません")
        );
        assert!(err(&FAKE.replace("kind = \"command\"\n", "")).contains("読めません"));
        assert!(err(&FAKE.replace("cmd = [\"/bin/true\"]", "cmd = []")).contains("コマンドが空"));
        assert!(
            err(&FAKE.replace(
                "cmd = [\"/bin/true\"]",
                "cmd = [\"/bin/true\"]\nmax_turns = 3"
            ))
            .contains("max_turns")
        );
        let llm = FAKE.replace(
            "kind = \"command\"\ncmd = [\"/bin/true\"]",
            "kind = \"local-llm\"\nendpoint = \"file:///x\"",
        );
        assert!(err(&llm).contains("endpoint"));
    }

    #[test]
    fn inputs_must_come_from_earlier_outputs() {
        // 存在しない入力
        assert!(
            err(&FAKE.replace(
                "inputs = [\"A.md\", \"B.md\"]",
                "inputs = [\"A.md\", \"X.md\"]"
            ))
            .contains("\"X.md\"")
        );
        // 同じ段階の outputs は「前の段階」ではない
        let same = FAKE.replace("inputs = [\"A.md\", \"B.md\"]", "inputs = [\"R.json\"]");
        assert!(err(&same).contains("\"R.json\""));
        // 後の段階の outputs も不可
        let later = FAKE.replace(
            "prompt = \"p/a.md\"",
            "prompt = \"p/a.md\"\ninputs = [\"R.json\"]",
        );
        assert!(err(&later).contains("\"R.json\""));
    }

    #[test]
    fn attempts_and_timeout_must_be_positive() {
        assert!(
            err(&FAKE.replace("max_attempts = 2", "max_attempts = 0")).contains("max_attempts")
        );
        assert!(err(&FAKE.replace("timeout_sec = 5", "timeout_sec = 0")).contains("timeout_sec"));
        assert!(err(&FAKE.replace("timeout_sec = 5", "timeout_sec = -1")).contains("読めません"));
        assert!(
            err(&FAKE.replace("max_attempts = 2", "max_attempts = 1.5")).contains("読めません")
        );
        assert!(err(&FAKE.replace("timeout_sec = 10\n", "")).contains("timeout_sec がありません"));
        assert!(err(&FAKE.replace("max_attempts = 1\n", "")).contains("max_attempts がありません"));
        // 人だけの段階でも、書いたなら正の数
        assert!(
            err(&FAKE.replace("approval = true", "approval = true\ntimeout_sec = 0"))
                .contains("timeout_sec")
        );
    }

    #[test]
    fn prompt_rules() {
        assert!(err(&FAKE.replace("prompt = \"p/a.md\"\n", "")).contains("prompt がありません"));
        assert!(
            err(&FAKE.replace("approval = true", "approval = true\nprompt = \"x.md\""))
                .contains("prompt があります")
        );
        assert!(err(&FAKE.replace("p/a.md", "../a.md")).contains(".."));
    }

    #[test]
    fn verdict_file_must_be_output() {
        assert!(
            err(&FAKE.replace("verdict_file = \"R.json\"", "verdict_file = \"V.json\""))
                .contains("verdict_file")
        );
    }

    #[test]
    fn bad_paths_and_ids() {
        for bad in ["/abs.md", "../up.md", "a/../../b", "", " "] {
            let t = FAKE.replace(
                "\"A.md\", \"B.md\"]\ngates",
                &format!("\"A.md\", \"B.md\", {bad:?}]\ngates"),
            );
            assert!(err(&t).contains("outputs"), "{bad:?}");
        }
        assert!(
            err(&FAKE.replace("\"A.md\", \"B.md\"]\ngates", "\"A.md\", \"A.md\"]\ngates"))
                .contains("重複")
        );
        assert!(
            err(&FAKE.replace(
                "gates = [\"build\", \"test\"]",
                "gates = [\"build\", \"build\"]"
            ))
            .contains("重複")
        );
        assert!(err(&FAKE.replace("id = \"c\"", "id = \"../c\"")).contains("先頭"));
        assert!(err(&FAKE.replace("id = \"c\"", "id = \"c/d\"")).contains("使える文字"));
        assert!(err(&FAKE.replace("name = \"fake\"", "name = \"\"")).contains("name"));
        assert!(err(&FAKE.replace("version = \"1\"", "version = \" \"")).contains("version"));
    }

    #[test]
    fn unknown_fields_rejected() {
        assert!(err(&FAKE.replace("approval = true", "approvel = true")).contains("approvel"));
        assert!(err(&format!("extra = 1\n{FAKE}")).contains("extra"));
        // 型の違い(真偽値に文字列)
        assert!(
            err(&FAKE.replace("approval = true", "approval = \"true\"")).contains("読めません")
        );
    }

    #[test]
    fn no_stages() {
        assert!(err("name = \"x\"\nversion = \"1\"\n").contains("stage が1つもありません"));
        assert!(err("").contains("読めません"));
    }

    #[test]
    fn all_errors_reported_together() {
        let t = FAKE
            .replace("max_attempts = 2", "max_attempts = 0")
            .replace("inputs = [\"A.md\", \"B.md\"]", "inputs = [\"Z.md\"]")
            .replace("id = \"c\"", "id = \"a\"");
        let e = err(&t);
        for frag in ["max_attempts", "\"Z.md\"", "重複"] {
            assert!(e.contains(frag), "{frag} が無い: {e}");
        }
    }

    // ---- 探索 ----

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn named(name: &str) -> String {
        FAKE.replace("name = \"fake\"", &format!("name = {name:?}"))
    }

    #[test]
    fn search_order() {
        let d = unique_dir("search_order");
        let (repo, home) = (d.join("repo"), d.join("home"));
        fs::create_dir_all(&repo).unwrap();

        // 何も無ければ組み込み
        let l = find("basic", &repo, Some(&home)).unwrap();
        assert_eq!(l.source, Source::Builtin);
        assert_eq!(l.text, BUILTIN_BASIC);

        // ユーザーの設定が組み込みより先
        let user = home.join(".config/kojo/protocols/basic.toml");
        write(&user, &named("basic"));
        let l = find("basic", &repo, Some(&home)).unwrap();
        assert_eq!(l.source, Source::User(user.clone()));
        assert_eq!(l.protocol.stages.len(), 3);

        // リポジトリがユーザーより先
        let r = repo.join(".kojo/protocols/basic.toml");
        write(
            &r,
            &named("basic").replace("version = \"1\"", "version = \"repo\""),
        );
        let l = find("basic", &repo, Some(&home)).unwrap();
        assert_eq!(l.source, Source::Repo(r));
        assert_eq!(l.protocol.version, "repo");

        // HOME が無くても動く
        let l = find("basic", &repo, None).unwrap();
        assert_eq!(l.protocol.version, "repo");
    }

    #[test]
    fn prompts_builtin_and_from_file() {
        let d = unique_dir("prompts");
        let repo = d.join("repo");
        let l = find("basic", &repo, None).unwrap();
        // 組み込みの工程が参照する雛形は、すべて組み込みにある
        for s in &l.protocol.stages {
            if let Some(p) = &s.prompt {
                assert!(l.prompt(p).unwrap().contains("{{goal}}"), "{p}");
            }
        }
        assert!(l.prompt("prompts/nope.md").is_err());
        assert!(l.prompt("../x.md").is_err());

        write(&repo.join(".kojo/protocols/fake.toml"), FAKE);
        write(&repo.join(".kojo/protocols/p/a.md"), "hello {{goal}}");
        let l = find("fake", &repo, None).unwrap();
        assert_eq!(l.prompt("p/a.md").unwrap(), "hello {{goal}}");
        assert!(l.prompt("p/b.md").is_err());
    }

    #[test]
    fn invalid_file_does_not_fall_back() {
        let d = unique_dir("no_fallback");
        let repo = d.join("repo");
        write(
            &repo.join(".kojo/protocols/basic.toml"),
            "name = \"basic\"\nversion = ",
        );
        let e = find("basic", &repo, None).unwrap_err();
        assert!(e.contains("basic.toml"), "{e}");
    }

    #[test]
    fn name_mismatch_and_not_found() {
        let d = unique_dir("mismatch");
        let repo = d.join("repo");
        write(&repo.join(".kojo/protocols/mine.toml"), &named("other"));
        assert!(
            find("mine", &repo, None)
                .unwrap_err()
                .contains("一致しません")
        );
        assert!(
            find("nothing", &repo, None)
                .unwrap_err()
                .contains("見つかりません")
        );
    }

    #[test]
    fn bad_protocol_names_rejected() {
        let d = unique_dir("bad_names");
        // 探索の外を読ませないための検査
        write(&d.join("evil.toml"), &named("evil"));
        for n in ["../evil", "a/b", "", ".hidden", "/etc/passwd"] {
            assert!(find(n, &d.join("repo"), None).is_err(), "{n:?}");
        }
    }

    #[test]
    fn directory_in_place_of_file_is_error() {
        let d = unique_dir("dir_as_file");
        let repo = d.join("repo");
        fs::create_dir_all(repo.join(".kojo/protocols/basic.toml")).unwrap();
        assert!(find("basic", &repo, None).is_err());
    }
}
