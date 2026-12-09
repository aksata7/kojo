//! タスクと段階の状態(§6.1)。
//!
//! - 状態を変えられるのは engine.rs だけ。変更する関数は [`crate::engine::Token`] を要求し、
//!   その値は engine.rs の中でしか作れない。
//! - 不正な遷移はエラーにする(パニックしない)。
//! - `AwaitingApproval → Approved` は、汎用の遷移では許さない(承認ファイルを読む関数だけが行う。M5)。
//! - 保存は一時ファイルに書いてから rename する。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine::Token;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum StageState {
    Pending,
    Running { attempt: u32 },
    GateFailed { attempt: u32, gate: String },
    AwaitingApproval,
    Approved { by: String },
    Rejected { by: String, reason: String },
    Escalated { reason: String },
    Done,
}

impl StageState {
    pub fn label(&self) -> &'static str {
        match self {
            StageState::Pending => "未着手",
            StageState::Running { .. } => "実行中",
            StageState::GateFailed { .. } => "不合格(やり直し待ち)",
            StageState::AwaitingApproval => "承認待ち",
            StageState::Approved { .. } => "承認済み",
            StageState::Rejected { .. } => "却下",
            StageState::Escalated { .. } => "エスカレーション",
            StageState::Done => "完了",
        }
    }
}

/// 汎用の遷移として許すもの。
fn allowed(from: &StageState, to: &StageState) -> bool {
    use StageState::*;
    match (from, to) {
        (Pending, Running { attempt }) => *attempt >= 1,
        // 再開: 中断された試行の次から
        (Running { attempt: a }, Running { attempt: b }) => b > a,
        (Running { attempt: a }, GateFailed { attempt: b, .. }) => a == b,
        (Running { .. }, AwaitingApproval | Done | Escalated { .. }) => true,
        (GateFailed { attempt: a, .. }, Running { attempt: b }) => b > a,
        (GateFailed { .. }, Escalated { .. }) => true,
        (AwaitingApproval, Rejected { .. }) => true,
        (Approved { .. }, Done) => true,
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageEntry {
    id: String,
    state: StageState,
    /// これまでに始めた試行の数(再開してもまたいで数える)。
    attempts_used: u32,
}

impl StageEntry {
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn state(&self) -> &StageState {
        &self.state
    }
    pub fn attempts_used(&self) -> u32 {
        self.attempts_used
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskState {
    pub task_id: String,
    pub goal: String,
    pub protocol_name: String,
    pub protocol_version: String,
    /// `git hash-object` で得た、コピーした工程ファイルのハッシュ。
    pub protocol_hash: String,
    pub worktree: PathBuf,
    pub branch: String,
    pub created_ms: u64,
    /// worktree を作ったときの元のコミット(差分の表示に使う)。古いタスクには無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    stages: Vec<StageEntry>,
}

impl TaskState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        task_id: &str,
        goal: &str,
        protocol_name: &str,
        protocol_version: &str,
        protocol_hash: &str,
        worktree: PathBuf,
        branch: &str,
        created_ms: u64,
        stage_ids: &[String],
    ) -> TaskState {
        TaskState {
            task_id: task_id.into(),
            goal: goal.into(),
            protocol_name: protocol_name.into(),
            protocol_version: protocol_version.into(),
            protocol_hash: protocol_hash.into(),
            worktree,
            branch: branch.into(),
            created_ms,
            base_commit: None,
            stages: stage_ids
                .iter()
                .map(|id| StageEntry {
                    id: id.clone(),
                    state: StageState::Pending,
                    attempts_used: 0,
                })
                .collect(),
        }
    }

    pub fn stages(&self) -> &[StageEntry] {
        &self.stages
    }

    /// 段階の状態を変える(engine.rs だけが呼べる)。不正な遷移はエラー。
    pub fn transition(&mut self, idx: usize, to: StageState, _t: &Token) -> Result<(), String> {
        let e = self
            .stages
            .get_mut(idx)
            .ok_or_else(|| format!("段階 {idx} はありません"))?;
        if !allowed(&e.state, &to) {
            return Err(format!(
                "段階 {:?}: {:?} から {:?} へは遷移できません",
                e.id, e.state, to
            ));
        }
        if let StageState::Running { attempt } = &to {
            e.attempts_used = e.attempts_used.max(*attempt);
        }
        e.state = to;
        Ok(())
    }

    /// `AwaitingApproval → Approved`。これを呼ぶのは engine.rs の、承認ファイルを読む関数
    /// (`engine::apply_decision`)だけ。
    pub(crate) fn mark_approved(&mut self, idx: usize, by: &str, _t: &Token) -> Result<(), String> {
        let e = self
            .stages
            .get_mut(idx)
            .ok_or_else(|| format!("段階 {idx} はありません"))?;
        if e.state != StageState::AwaitingApproval {
            return Err(format!(
                "段階 {:?} は承認待ちではありません({})",
                e.id,
                e.state.label()
            ));
        }
        if by.trim().is_empty() {
            return Err("承認者が空です".into());
        }
        e.state = StageState::Approved { by: by.into() };
        Ok(())
    }

    pub fn load(path: &Path) -> Result<TaskState, String> {
        let text = fs::read_to_string(path)
            .map_err(|e| format!("{} を読めません: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("{} が壊れています: {e}", path.display()))
    }

    /// 一時ファイルに書いてから rename する(途中で止まっても半端なファイルを残さない)。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        let mut f =
            fs::File::create(&tmp).map_err(|e| format!("{} を作れません: {e}", tmp.display()))?;
        f.write_all(json.as_bytes())
            .and_then(|_| f.write_all(b"\n"))
            .and_then(|_| f.sync_all())
            .map_err(|e| format!("{} に書けません: {e}", tmp.display()))?;
        fs::rename(&tmp, path).map_err(|e| format!("{} を置き換えられません: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use StageState::*;

    fn st() -> TaskState {
        TaskState::new(
            "t",
            "g",
            "p",
            "1",
            "abc",
            PathBuf::from("/w"),
            "kojo/t",
            0,
            &["a".into(), "b".into()],
        )
    }

    fn run(a: u32) -> StageState {
        Running { attempt: a }
    }

    #[test]
    fn normal_path() {
        let t = Token::for_tests();
        let mut s = st();
        s.transition(0, run(1), &t).unwrap();
        s.transition(
            0,
            GateFailed {
                attempt: 1,
                gate: "test".into(),
            },
            &t,
        )
        .unwrap();
        s.transition(0, run(2), &t).unwrap();
        s.transition(0, Done, &t).unwrap();
        assert_eq!(s.stages()[0].attempts_used(), 2);
        assert_eq!(s.stages()[1].state(), &Pending);
    }

    #[test]
    fn invalid_transitions_are_errors() {
        let t = Token::for_tests();
        let mut s = st();
        // 未着手から完了・承認待ち・承認済みへは飛べない
        for to in [Done, AwaitingApproval, Approved { by: "x".into() }, run(0)] {
            assert!(s.transition(0, to.clone(), &t).is_err(), "{to:?}");
        }
        s.transition(0, run(1), &t).unwrap();
        s.transition(0, AwaitingApproval, &t).unwrap();
        // 承認待ちから承認済みへは、汎用の遷移では進めない
        assert!(s.transition(0, Approved { by: "x".into() }, &t).is_err());
        // 承認済みの段階を、もう一度承認・却下はできない
        let mut s2 = s.clone();
        s2.mark_approved(0, "alice", &t).unwrap();
        assert!(s2.mark_approved(0, "bob", &t).is_err());
        assert!(
            s2.transition(
                0,
                Rejected {
                    by: "b".into(),
                    reason: "r".into()
                },
                &t
            )
            .is_err()
        );
        s2.transition(0, Done, &t).unwrap();
        // 承認者が空なら承認しない、承認待ちでない段階は承認できない
        assert!(s.clone().mark_approved(0, " ", &t).is_err());
        assert!(s.clone().mark_approved(1, "alice", &t).is_err());
        assert!(s.transition(0, Done, &t).is_err());
        assert!(s.transition(0, run(2), &t).is_err());
        // 完了は終わり
        s.transition(1, run(1), &t).unwrap();
        s.transition(1, Done, &t).unwrap();
        for to in [Pending, run(2), Escalated { reason: "r".into() }] {
            assert!(s.transition(1, to, &t).is_err());
        }
        // 試行番号は戻れない
        let mut s = st();
        s.transition(0, run(2), &t).unwrap();
        assert!(s.transition(0, run(2), &t).is_err());
        assert!(s.transition(0, run(1), &t).is_err());
        assert!(
            s.transition(
                0,
                GateFailed {
                    attempt: 1,
                    gate: "x".into()
                },
                &t
            )
            .is_err()
        );
        assert!(s.transition(9, run(1), &t).is_err());
    }

    #[test]
    fn rejected_is_terminal() {
        let t = Token::for_tests();
        let mut s = st();
        s.transition(0, run(1), &t).unwrap();
        s.transition(0, AwaitingApproval, &t).unwrap();
        s.transition(
            0,
            Rejected {
                by: "a".into(),
                reason: "r".into(),
            },
            &t,
        )
        .unwrap();
        for to in [Pending, run(2), Done, AwaitingApproval] {
            assert!(s.transition(0, to, &t).is_err());
        }
        assert!(s.mark_approved(0, "a", &t).is_err());
    }

    #[test]
    fn escalated_is_terminal_for_generic_transitions() {
        let t = Token::for_tests();
        let mut s = st();
        s.transition(0, run(1), &t).unwrap();
        s.transition(0, Escalated { reason: "r".into() }, &t)
            .unwrap();
        for to in [Pending, run(2), Done] {
            assert!(s.transition(0, to, &t).is_err());
        }
    }

    #[test]
    fn save_and_load_roundtrip() {
        let d = crate::testutil::unique_dir("state_roundtrip");
        let p = d.join("state.json");
        let t = Token::for_tests();
        let mut s = st();
        s.transition(0, run(1), &t).unwrap();
        s.transition(
            0,
            GateFailed {
                attempt: 1,
                gate: "test".into(),
            },
            &t,
        )
        .unwrap();
        s.save(&p).unwrap();
        assert_eq!(TaskState::load(&p).unwrap(), s);
        // 2回目の保存も rename で置き換わる
        s.transition(0, run(2), &t).unwrap();
        s.save(&p).unwrap();
        assert_eq!(TaskState::load(&p).unwrap(), s);
        assert!(!d.join("state.json.tmp").exists());
    }

    #[test]
    fn broken_state_file_is_error() {
        let d = crate::testutil::unique_dir("state_broken");
        let p = d.join("state.json");
        for bad in ["", "{", "{\"task_id\":1}", "null"] {
            fs::write(&p, bad).unwrap();
            assert!(TaskState::load(&p).is_err(), "{bad}");
        }
        // 知らない状態名
        let mut v: serde_json::Value = serde_json::to_value(st()).unwrap();
        v["stages"][0]["state"]["state"] = "approved_by_ai".into();
        fs::write(&p, v.to_string()).unwrap();
        assert!(TaskState::load(&p).is_err());
    }
}
