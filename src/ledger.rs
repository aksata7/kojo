//! 記録帳(`ledger.jsonl`、§6.4)。1行1イベントの JSON。追記のみで、書き換えも削除もしない。
//!
//! 共通の項目: `ts_ms`(Unix 時刻のミリ秒)、`task`、`event`、あれば `stage`。
//! 残りの項目はイベントごとに違う。環境変数は名前だけを残す(値は残さない)。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

pub fn path(task_dir: &Path) -> PathBuf {
    task_dir.join("ledger.jsonl")
}

/// 1行追記する。`fields` はオブジェクト(共通の項目は自動で足す)。
pub fn append(
    task_dir: &Path,
    task: &str,
    stage: Option<&str>,
    event: &str,
    fields: Value,
) -> Result<(), String> {
    let mut m = Map::new();
    m.insert("ts_ms".into(), json!(crate::task::now_ms()));
    m.insert("task".into(), json!(task));
    if let Some(s) = stage {
        m.insert("stage".into(), json!(s));
    }
    m.insert("event".into(), json!(event));
    if let Value::Object(extra) = fields {
        for (k, v) in extra {
            // 共通の項目は上書きさせない
            m.entry(k).or_insert(v);
        }
    }
    let mut line = serde_json::to_string(&Value::Object(m)).map_err(|e| e.to_string())?;
    line.push('\n');
    let p = path(task_dir);
    let mut f = OpenOptions::new()
        .append(true)
        .create(true)
        .open(&p)
        .map_err(|e| format!("{} を開けません: {e}", p.display()))?;
    // 1回の write で1行を書く(O_APPEND なので行の途中に他の書き込みが混ざらない)
    f.write_all(line.as_bytes())
        .map_err(|e| format!("{} に書けません: {e}", p.display()))
}

/// claude の `--output-format json` の出力から、使ったトークン数などを取り出す。
/// 取れなければ None(記録しない)。AI の出力はデータとして扱い、決まった項目だけを数値として読む。
pub fn agent_usage(stdout: &Path) -> Option<Value> {
    let bytes = fs::read(stdout).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    let obj = v.as_object()?;
    let mut out = Map::new();
    if let Some(Value::Object(u)) = obj.get("usage") {
        let mut usage = Map::new();
        for (k, val) in u {
            if val.is_u64() {
                usage.insert(k.clone(), val.clone());
            }
        }
        if !usage.is_empty() {
            out.insert("usage".into(), Value::Object(usage));
        }
    }
    for k in [
        "total_cost_usd",
        "num_turns",
        "duration_ms",
        "duration_api_ms",
    ] {
        if let Some(n) = obj.get(k).filter(|n| n.is_number()) {
            out.insert(k.into(), n.clone());
        }
    }
    // 使ったモデルの名前: claude は modelUsage のキー、OpenAI 互換(llama-server など)は model
    let mut models: Vec<Value> = Vec::new();
    if let Some(Value::Object(mu)) = obj.get("modelUsage") {
        models.extend(mu.keys().map(|k| Value::String(k.clone())));
    }
    if let Some(Value::String(m)) = obj.get("model") {
        models.push(Value::String(m.clone()));
    }
    if !models.is_empty() {
        out.insert("models".into(), Value::Array(models));
    }
    if out.is_empty() {
        None
    } else {
        Some(Value::Object(out))
    }
}

// ---- トークンの集計(kojo status --json、kojo bench) ----

/// エージェントのトークンと費用の合計。取れなかった値は None(0 と区別する)。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Usage {
    /// claude など command のエージェント。入力はキャッシュの読み書きを含む。
    pub claude_in: Option<u64>,
    pub claude_out: Option<u64>,
    /// claude が出す API 料金の換算(サブスクなら請求額ではなく目安)。
    pub claude_cost_usd: Option<f64>,
    /// ローカル AI(local-llm)。料金はかからない。
    pub local_in: Option<u64>,
    pub local_out: Option<u64>,
}

fn add_opt(sum: &mut Option<u64>, v: Option<u64>) {
    if let Some(v) = v {
        *sum = Some(sum.unwrap_or(0) + v);
    }
}

impl Usage {
    /// 記録帳の `agent_run` 1つ分を足す。どのエージェントが local-llm かは工程で判断する。
    pub fn add_agent_run(&mut self, ev: &Value, proto: &crate::protocol::Protocol) {
        let local = ev["agent"]
            .as_str()
            .and_then(|a| proto.agents.get(a))
            .is_some_and(|a| matches!(a, crate::protocol::Agent::LocalLlm { .. }));
        let u = &ev["usage"]["usage"];
        if local {
            add_opt(&mut self.local_in, u["prompt_tokens"].as_u64());
            add_opt(&mut self.local_out, u["completion_tokens"].as_u64());
        } else {
            // キャッシュから読んだ分・書いた分も、入力として数える
            let input = [
                "input_tokens",
                "cache_creation_input_tokens",
                "cache_read_input_tokens",
            ]
            .iter()
            .filter_map(|k| u[*k].as_u64())
            .reduce(|a, b| a + b);
            add_opt(&mut self.claude_in, input);
            add_opt(&mut self.claude_out, u["output_tokens"].as_u64());
            if let Some(c) = ev["usage"]["total_cost_usd"].as_f64() {
                self.claude_cost_usd = Some(self.claude_cost_usd.unwrap_or(0.0) + c);
            }
        }
    }

    pub fn add(&mut self, o: &Usage) {
        add_opt(&mut self.claude_in, o.claude_in);
        add_opt(&mut self.claude_out, o.claude_out);
        if let Some(c) = o.claude_cost_usd {
            self.claude_cost_usd = Some(self.claude_cost_usd.unwrap_or(0.0) + c);
        }
        add_opt(&mut self.local_in, o.local_in);
        add_opt(&mut self.local_out, o.local_out);
    }

    pub fn is_empty(&self) -> bool {
        *self == Usage::default()
    }

    /// 値のある項目だけの JSON。
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        let mut put = |k: &str, v: Option<Value>| {
            if let Some(v) = v {
                m.insert(k.into(), v);
            }
        };
        put("claude_in_tokens", self.claude_in.map(Value::from));
        put("claude_out_tokens", self.claude_out.map(Value::from));
        put("claude_cost_usd", self.claude_cost_usd.map(Value::from));
        put("local_in_tokens", self.local_in.map(Value::from));
        put("local_out_tokens", self.local_out.map(Value::from));
        Value::Object(m)
    }
}

// ---- 表示(kojo log) ----

/// Unix 時刻(ミリ秒)を UTC の "YYYY-MM-DD HH:MM:SS.mmm" に変換する(日付ライブラリを使わない)。
pub fn format_ts(ms: u64) -> String {
    let secs = ms / 1000;
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (y, mo, d) = civil_from_days(days);
    format!(
        "{y:04}-{mo:02}-{d:02} {:02}:{:02}:{:02}.{:03}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60,
        ms % 1000
    )
}

/// 1970-01-01 からの日数を (年, 月, 日) に(Howard Hinnant の方法)。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// 記録帳を人が読む形にする。壊れた行があっても止まらずに、その旨を表示する。
pub fn render(text: &str) -> String {
    let mut out = String::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let Ok(Value::Object(m)) = serde_json::from_str::<Value>(line) else {
            out.push_str(&format!("(壊れた行 {}) {line}\n", i + 1));
            continue;
        };
        let ts = m
            .get("ts_ms")
            .and_then(Value::as_u64)
            .map(format_ts)
            .unwrap_or_else(|| "????-??-?? ??:??:??.???".into());
        let stage = m.get("stage").and_then(Value::as_str).unwrap_or("-");
        let event = m.get("event").and_then(Value::as_str).unwrap_or("?");
        let rest: Vec<String> = m
            .iter()
            .filter(|(k, _)| !matches!(k.as_str(), "ts_ms" | "task" | "stage" | "event"))
            .map(|(k, v)| match v {
                Value::String(s) => format!("{k}={s}"),
                other => format!("{k}={other}"),
            })
            .collect();
        out.push_str(&format!(
            "{ts}  {stage:<10} {event:<18} {}\n",
            rest.join(" ")
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::unique_dir;

    #[test]
    fn agent_usage_records_model_names() {
        let d = unique_dir("ledger_models");
        let p = d.join("out.json");
        fs::create_dir_all(&d).unwrap();
        fs::write(
            &p,
            r#"{"type":"result","usage":{"input_tokens":1},"modelUsage":{"claude-x":{},"claude-y":{}}}"#,
        )
        .unwrap();
        assert_eq!(
            agent_usage(&p).unwrap()["models"],
            json!(["claude-x", "claude-y"])
        );
        // OpenAI 互換(llama-server など)
        fs::write(&p, r#"{"model":"qwen-local","usage":{"prompt_tokens":3}}"#).unwrap();
        let u = agent_usage(&p).unwrap();
        assert_eq!(u["models"], json!(["qwen-local"]));
        assert_eq!(u["usage"]["prompt_tokens"], 3);
        // 無ければ出さない
        fs::write(&p, r#"{"usage":{"input_tokens":1}}"#).unwrap();
        assert!(agent_usage(&p).unwrap().get("models").is_none());
    }

    #[test]
    fn timestamps() {
        assert_eq!(format_ts(0), "1970-01-01 00:00:00.000");
        assert_eq!(format_ts(1_765_087_200_000), "2025-12-07 06:00:00.000");
        assert_eq!(format_ts(951_782_400_123), "2000-02-29 00:00:00.123");
        assert_eq!(format_ts(4_107_542_399_999), "2100-02-28 23:59:59.999");
        assert_eq!(format_ts(4_107_542_400_000), "2100-03-01 00:00:00.000");
    }

    #[test]
    fn append_only_and_common_fields() {
        let d = unique_dir("ledger_append");
        append(&d, "0001", None, "task_created", json!({"version": "1"})).unwrap();
        let first = fs::read_to_string(path(&d)).unwrap();
        append(
            &d,
            "0001",
            Some("impl"),
            "gate_result",
            json!({"gate": "test", "exit_code": 1, "event": "forged", "task": "x"}),
        )
        .unwrap();
        let all = fs::read_to_string(path(&d)).unwrap();
        // 前の行はそのまま(追記のみ)
        assert!(all.starts_with(&first));
        let lines: Vec<Value> = all
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1]["event"], "gate_result");
        assert_eq!(lines[1]["task"], "0001");
        assert_eq!(lines[1]["stage"], "impl");
        assert_eq!(lines[1]["exit_code"], 1);
        assert!(lines[1]["ts_ms"].as_u64().unwrap() > 1_700_000_000_000);
        assert!(lines[0].get("stage").is_none());
    }

    #[test]
    fn usage_from_claude_json() {
        let d = unique_dir("ledger_usage");
        let p = d.join("out");
        fs::write(
            &p,
            r#"{"type":"result","result":"完了しました","total_cost_usd":0.12,"num_turns":4,
               "usage":{"input_tokens":100,"output_tokens":20,"cache_read_input_tokens":5,"service_tier":"standard"}}"#,
        )
        .unwrap();
        let u = agent_usage(&p).unwrap();
        assert_eq!(u["usage"]["input_tokens"], 100);
        assert_eq!(u["usage"]["output_tokens"], 20);
        assert!(u["usage"].get("service_tier").is_none());
        assert_eq!(u["total_cost_usd"], 0.12);
        assert_eq!(u["num_turns"], 4);
        assert!(u.get("result").is_none(), "AI の文章は残さない");

        for bad in [
            "",
            "not json",
            "[]",
            "{\"result\":\"x\"}",
            "{\"usage\":\"many\"}",
        ] {
            fs::write(&p, bad).unwrap();
            assert!(agent_usage(&p).is_none(), "{bad}");
        }
        assert!(agent_usage(&d.join("missing")).is_none());
    }

    #[test]
    fn render_handles_broken_lines_and_crlf() {
        let text = "{\"ts_ms\":0,\"task\":\"t\",\"event\":\"task_created\",\"version\":\"1\"}\r\n\
                    broken\n\
                    \n\
                    {\"ts_ms\":1000,\"task\":\"t\",\"stage\":\"a\",\"event\":\"gate_result\",\"gate\":\"test\",\"exit_code\":0}";
        let r = render(text);
        let lines: Vec<&str> = r.lines().collect();
        assert_eq!(lines.len(), 3, "{r}");
        assert!(lines[0].starts_with("1970-01-01 00:00:00.000  -"));
        assert!(lines[0].contains("task_created") && lines[0].contains("version=1"));
        assert_eq!(lines[1], "(壊れた行 2) broken");
        assert!(lines[2].contains("gate=test") && lines[2].contains("exit_code=0"));
    }
}
